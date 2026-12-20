//! 把 Cranelift 生成的目标文件与 Konlina 运行时链接成单文件可执行程序。
//!
//! 做法：生成一个极小的 Rust 入口 shim，用 `rustc` 完成最终链接——
//! shim 声明并调用目标文件导出的 `konlina_main`，同时通过
//! `--extern konlina_runtime=<rlib>` 引入静态运行时，并调用 `force_link()`
//! 确保所有运行时导出符号都进入最终镜像。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static BUILD_SEQ: AtomicU64 = AtomicU64::new(0);

const SHIM_SRC: &str = r#"
extern crate konlina_runtime;

extern "C" {
    fn konlina_main() -> i32;
}

fn main() {
    konlina_runtime::force_link();
    let code = unsafe { konlina_main() };
    std::process::exit(code);
}
"#;

/// 默认并入的系统 C 运行时/库。
///
/// - Linux GNU（glibc）：显式追加 `libm`、`libc`、`pthread`、`dl`、`rt`，
///   这样 `extern "C"` 直接调用 `abs` / `floor` / `pow` / `sin` 等 libc/libm 函数无需额外配置；
/// - Windows：MSVC/UCRT 由 rustc 默认链接（`abs` / `floor` / `pow` 等 UCRT 符号可直接用）；
/// - 其他平台沿用 rustc 目标默认 C 运行时（macOS libSystem 等）。
fn default_system_link_args() -> &'static [&'static str] {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        &["-lm", "-lc", "-lpthread", "-ldl", "-lrt"]
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        &[]
    }
}

/// 链接目标文件 `obj` 为可执行文件 `out`。
pub fn link_executable(obj: &[u8], out: &Path) -> Result<(), String> {
    // 同进程内可能并发链接（测试并行），临时目录必须唯一。
    let seq = BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir = env::temp_dir().join(format!(
        "konlina-build-{}-{}-{}",
        std::process::id(),
        nanos,
        seq
    ));
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("无法创建临时目录 {}: {}", tmp_dir.display(), e))?;

    let obj_path = tmp_dir.join("program.o");
    fs::write(&obj_path, obj)
        .map_err(|e| format!("无法写入目标文件 {}: {}", obj_path.display(), e))?;
    let shim_path = tmp_dir.join("shim.rs");
    fs::write(&shim_path, SHIM_SRC)
        .map_err(|e| format!("无法写入入口 shim {}: {}", shim_path.display(), e))?;

    let result = (|| -> Result<(), String> {
        let rlib = find_runtime_rlib()?;
        let deps_dir = rlib
            .parent()
            .ok_or_else(|| "运行时静态库路径异常".to_string())?
            .to_path_buf();
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("无法创建输出目录 {}: {}", parent.display(), e))?;
            }
        }

        let mut cmd = Command::new("rustc");
        cmd.arg("--edition")
            .arg("2021")
            .arg("-O")
            .arg(&shim_path)
            .arg("-o")
            .arg(out)
            .arg("--extern")
            .arg(format!("konlina_runtime={}", rlib.display()))
            .arg("-L")
            .arg(format!("dependency={}", deps_dir.display()))
            .arg("-C")
            .arg(format!("link-arg={}", obj_path.display()));
        // 默认链接系统 C 库（Linux GNU = glibc/libm 等；Windows = rustc 自带的 UCRT）
        for lib in default_system_link_args() {
            cmd.arg("-C").arg(format!("link-arg={}", lib));
        }
        let output = cmd
            .output()
            .map_err(|e| format!("无法启动 rustc 进行链接：{}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("链接失败：\n{}", stderr.trim()));
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

/// 查找 `konlina-runtime` 的 `.rlib`：优先当前可执行文件旁的 `deps/`，
/// 其次 workspace 的 `target/{debug,release}/deps/`。
fn find_runtime_rlib() -> Result<PathBuf, String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("deps"));
        }
    }
    if let Ok(manifest) = env::var("CARGO_MANIFEST_DIR") {
        let base = PathBuf::from(manifest);
        let root = base
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .unwrap_or(base);
        for profile in ["debug", "release"] {
            dirs.push(root.join("target").join(profile).join("deps"));
            dirs.push(root.join("target").join(profile));
        }
    }
    // 也支持 target 目录被重定向（CARGO_TARGET_DIR）
    if let Ok(target) = env::var("CARGO_TARGET_DIR") {
        for profile in ["debug", "release"] {
            dirs.push(PathBuf::from(&target).join(profile).join("deps"));
        }
    }

    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        for ent in entries.flatten() {
            let name = ent.file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".rlib") {
                continue;
            }
            if !(name.starts_with("libkonlina_runtime-") || name.starts_with("konlina_runtime-")) {
                continue;
            }
            let Ok(meta) = ent.metadata() else { continue };
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            if newest.as_ref().map(|(t, _)| modified > *t).unwrap_or(true) {
                newest = Some((modified, ent.path()));
            }
        }
        if let Some((_, path)) = newest {
            return Ok(path);
        }
    }

    Err("找不到 konlina-runtime 静态库（rlib）；请确认通过 cargo 构建，且运行时 rlib 位于 konlinac 可执行文件旁或 deps 目录".into())
}
