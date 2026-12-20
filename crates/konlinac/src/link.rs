//! 把 Cranelift 生成的目标文件与 Konlina 运行时静态库直接链接成单文件可执行程序。
//!
//! 不再调用宿主 `rustc` 生成入口 shim：
//! - 运行时以 `staticlib` 形态随工作区构建（内含运行时 + Rust std）；
//! - 直接调用平台链接器（Windows: 工具链自带的 `lld-link`/`rust-lld`，
//!   Linux: `ld.lld`/`rust-lld` + glibc CRT）；
//! - Windows 直接以 `konlina_main` 为 PE 入口点；Linux 由 Cranelift 额外生成一个
//!   极小的 `main() -> i32` 入口桩对象，调用 `konlina_main` 并交给 CRT 退出。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static BUILD_SEQ: AtomicU64 = AtomicU64::new(0);

/// 构建 `konlinac` 时记录的工具链 sysroot（build.rs 注入），用于定位随工具链附带的 lld。
const BUILD_RUST_SYSROOT: &str = env!("KONLINA_RUST_SYSROOT");
const BUILD_RUST_HOST: &str = env!("KONLINA_RUST_HOST");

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
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("无法创建输出目录 {}: {}", parent.display(), e))?;
        }
    }

    let result = link_platform(&obj_path, &tmp_dir, out);
    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

// ======================================================================
// 平台链接分支
// ======================================================================

#[cfg(target_os = "windows")]
fn link_platform(obj_path: &Path, _tmp_dir: &Path, out: &Path) -> Result<(), String> {
    let env_info = windows_link_env()?;
    let runtime = find_runtime_staticlib()?;

    let mut cmd = Command::new(&env_info.linker.exe);
    cmd.args(&env_info.linker.prefix);
    cmd.arg("/NOLOGO")
        .arg(format!("/OUT:{}", out.display()))
        .arg("/SUBSYSTEM:CONSOLE")
        .arg("/ENTRY:konlina_main")
        .arg(format!("/LIBPATH:{}", env_info.sdk_um.display()))
        .arg(format!("/LIBPATH:{}", env_info.sdk_ucrt.display()))
        .arg(format!("/LIBPATH:{}", env_info.msvc_lib.display()))
        .arg(obj_path)
        .arg(&runtime);

    // 运行时 staticlib 的 native-static-libs 依赖（MSVC/UCRT + 系统库）
    for lib in [
        "kernel32.lib",
        "ntdll.lib",
        "userenv.lib",
        "ws2_32.lib",
        "dbghelp.lib",
        "vcruntime.lib",
        "ucrt.lib",
        "msvcrt.lib",
    ] {
        cmd.arg(lib);
    }

    run_linker(&mut cmd, out)
}

#[cfg(target_os = "linux")]
fn link_platform(obj_path: &Path, tmp_dir: &Path, out: &Path) -> Result<(), String> {
    let runtime = find_runtime_staticlib()?;
    let linker = find_unix_lld()?;

    // Cranelift 生成极小入口桩：`main() -> i32 { konlina_main() }`
    let entry_path = tmp_dir.join("entry.o");
    let stub = konlina_codegen::emit_entry_stub()
        .map_err(|e| format!("生成入口桩目标文件失败：{}", e))?;
    fs::write(&entry_path, stub)
        .map_err(|e| format!("无法写入入口桩 {}: {}", entry_path.display(), e))?;

    let sys = find_linux_system_objects()?;
    let mut cmd = Command::new(&linker.exe);
    cmd.args(&linker.prefix);
    cmd.arg("-o").arg(out);
    if let Some(loader) = &sys.dynamic_linker {
        cmd.arg("-dynamic-linker").arg(loader);
    }
    // CRT 启动对象顺序：crt1.o crti.o [crtbegin.o]
    cmd.arg(&sys.crt1);
    if let Some(p) = &sys.crti {
        cmd.arg(p);
    }
    if let Some(p) = &sys.crtbegin {
        cmd.arg(p);
    }
    // 入口桩 + 程序目标文件 + 运行时静态库 + 系统库；归档必须放在引用它的对象之后
    cmd.arg(&entry_path).arg(obj_path).arg(&runtime);
    for dir in &sys.lib_dirs {
        cmd.arg(format!("-L{}", dir.display()));
    }
    for lib in ["-lc", "-lm", "-lpthread", "-ldl", "-lrt", "-lgcc_s", "-lgcc", "-lutil"] {
        cmd.arg(lib);
    }
    if let Some(p) = &sys.crtend {
        cmd.arg(p);
    }
    if let Some(p) = &sys.crtn {
        cmd.arg(p);
    }
    run_linker(&mut cmd, out)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn link_platform(_obj_path: &Path, _tmp_dir: &Path, _out: &Path) -> Result<(), String> {
    Err("当前平台暂不支持直接链接：仅实现了 Windows（lld-link/rust-lld）与 Linux（ld.lld/rust-lld）".into())
}

fn run_linker(cmd: &mut Command, _out: &Path) -> Result<(), String> {
    let output = cmd
        .output()
        .map_err(|e| format!("无法启动链接器 {:?}：{}", cmd.get_program(), e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "链接失败（{}）：\n{}{}",
            cmd.get_program().to_string_lossy(),
            stderr.trim(),
            if stdout.trim().is_empty() {
                String::new()
            } else {
                format!("\n{}", stdout.trim())
            }
        ));
    }
    Ok(())
}

// ======================================================================
// 运行时 staticlib 查找
// ======================================================================

/// 查找 `konlina-runtime` 的静态库（`staticlib` crate-type 的产物）：
/// 优先同目录/deps，其次 workspace `target/{debug,release}/deps`，以及 `CARGO_TARGET_DIR`。
fn find_runtime_staticlib() -> Result<PathBuf, String> {
    if let Ok(p) = env::var("KONLINA_RUNTIME_LIB") {
        let path = PathBuf::from(&p);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!("KONLINA_RUNTIME_LIB 指向的文件不存在：{}", p));
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("deps"));
            if dir.file_name().map(|n| n == "deps").unwrap_or(false) {
                if let Some(root) = dir.parent() {
                    dirs.push(root.to_path_buf());
                    dirs.push(root.join("deps"));
                }
            }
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
    if let Ok(target) = env::var("CARGO_TARGET_DIR") {
        for profile in ["debug", "release"] {
            dirs.push(PathBuf::from(&target).join(profile).join("deps"));
            dirs.push(PathBuf::from(&target).join(profile));
        }
    }
    // 当前技能/测试可能从 crate 目录启动：补上仓库根 target
    if let Ok(cwd) = env::current_dir() {
        for anc in cwd.ancestors() {
            for profile in ["debug", "release"] {
                dirs.push(anc.join("target").join(profile).join("deps"));
            }
        }
    }

    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for ent in entries.flatten() {
            let name = ent.file_name();
            let name = name.to_string_lossy();
            if !runtime_staticlib_name(&name) {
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

    Err("找不到 konlina-runtime 静态库（staticlib）；请确认通过 cargo 构建（runtime 的 crate-type 需含 staticlib），或设置 KONLINA_RUNTIME_LIB".into())
}

#[cfg(target_os = "windows")]
fn runtime_staticlib_name(name: &str) -> bool {
    name == "konlina_runtime.lib"
        || (name.starts_with("konlina_runtime-") && name.ends_with(".lib"))
}

#[cfg(not(target_os = "windows"))]
fn runtime_staticlib_name(name: &str) -> bool {
    name == "libkonlina_runtime.a"
        || (name.starts_with("libkonlina_runtime-") && name.ends_with(".a"))
}

// ======================================================================
// 工具链 sysroot / lld 定位
// ======================================================================

#[derive(Clone)]
struct LinkerTool {
    exe: PathBuf,
    prefix: Vec<String>,
}

fn candidate_sysroots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(p) = env::var("KONLINA_RUST_SYSROOT") {
        if !p.trim().is_empty() {
            out.push(PathBuf::from(p));
        }
    }
    if !BUILD_RUST_SYSROOT.trim().is_empty() {
        out.push(PathBuf::from(BUILD_RUST_SYSROOT));
    }
    // 本机常见 rustup 位置（build.rs 的 sysroot 在目标机迁移后可能不存在）
    if let Ok(home) = env::var("RUSTUP_HOME") {
        out.extend(scan_rustup_toolchains(Path::new(&home)));
    }
    if let Ok(home) = env::var("HOME") {
        out.extend(scan_rustup_toolchains(&Path::new(&home).join(".rustup")));
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        out.extend(scan_rustup_toolchains(&Path::new(&profile).join(".rustup")));
    }
    out
}

fn scan_rustup_toolchains(rustup: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(rustup.join("toolchains")) else { return out };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.reverse();
    out.extend(dirs);
    out
}

fn host_triples() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(h) = env::var("KONLINA_RUST_HOST") {
        if !h.trim().is_empty() {
            v.push(h);
        }
    }
    if !BUILD_RUST_HOST.trim().is_empty() && !v.contains(&BUILD_RUST_HOST.to_string()) {
        v.push(BUILD_RUST_HOST.to_string());
    }
    // 编译目标三元组（通常与 host 一致）
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        v.push("x86_64-pc-windows-msvc".into());
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        v.push("x86_64-unknown-linux-gnu".into());
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        v.push("aarch64-unknown-linux-gnu".into());
    }
    v.sort();
    v.dedup();
    v
}

// ======================================================================
// Windows：系统库目录 + lld-link/rust-lld/link.exe
// ======================================================================

#[cfg(target_os = "windows")]
#[derive(Clone)]
struct WindowsLinkEnv {
    linker: LinkerTool,
    sdk_um: PathBuf,
    sdk_ucrt: PathBuf,
    msvc_lib: PathBuf,
}

#[cfg(target_os = "windows")]
fn windows_link_env() -> Result<WindowsLinkEnv, String> {
    static CACHE: OnceLock<Result<WindowsLinkEnv, String>> = OnceLock::new();
    CACHE
        .get_or_init(discover_windows_link_env)
        .clone()
}

#[cfg(target_os = "windows")]
fn discover_windows_link_env() -> Result<WindowsLinkEnv, String> {
    let (sdk_um, sdk_ucrt) = find_windows_sdk_lib_dirs()?;
    let msvc_lib = find_msvc_lib_dir()?;
    let linker = find_windows_linker(&msvc_lib)?;
    Ok(WindowsLinkEnv { linker, sdk_um, sdk_ucrt, msvc_lib })
}

#[cfg(target_os = "windows")]
fn windows_arch_dir() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        "x64"
    }
}

#[cfg(target_os = "windows")]
fn version_key(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u64>().ok())
        .collect()
}

#[cfg(target_os = "windows")]
fn windows_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in ["ProgramFiles(x86)", "ProgramFiles", "SystemDrive"] {
        if let Ok(v) = env::var(key) {
            if key == "SystemDrive" {
                roots.push(PathBuf::from(format!("{}\\", v)));
            } else {
                roots.push(PathBuf::from(v));
            }
        }
    }
    roots.push(PathBuf::from(r"C:\Program Files (x86)"));
    roots.push(PathBuf::from(r"C:\Program Files"));
    roots
}

#[cfg(target_os = "windows")]
fn find_windows_sdk_lib_dirs() -> Result<(PathBuf, PathBuf), String> {
    if let (Ok(um), Ok(ucrt)) = (env::var("KONLINA_SDK_UM_LIB"), env::var("KONLINA_SDK_UCRT_LIB")) {
        let um = PathBuf::from(um);
        let ucrt = PathBuf::from(ucrt);
        if um.join("kernel32.lib").is_file() && ucrt.join("ucrt.lib").is_file() {
            return Ok((um, ucrt));
        }
    }
    let arch = windows_arch_dir();
    let mut lib_roots: Vec<PathBuf> = Vec::new();
    if let Ok(d) = env::var("WindowsSdkDir") {
        let p = PathBuf::from(d);
        lib_roots.push(p.join("Lib"));
        lib_roots.push(p);
    }
    for root in windows_roots() {
        lib_roots.push(root.join("Windows Kits").join("10").join("Lib"));
    }
    let mut candidates: Vec<(Vec<u64>, PathBuf, PathBuf)> = Vec::new();
    for base in lib_roots {
        let Ok(entries) = fs::read_dir(&base) else { continue };
        for ent in entries.flatten() {
            let dir = ent.path();
            if !dir.is_dir() {
                continue;
            }
            let um = dir.join("um").join(arch);
            let ucrt = dir.join("ucrt").join(arch);
            if um.join("kernel32.lib").is_file() && ucrt.join("ucrt.lib").is_file() {
                let key = version_key(&ent.file_name().to_string_lossy());
                candidates.push((key, um, ucrt));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
        .into_iter()
        .next()
        .map(|(_, um, ucrt)| (um, ucrt))
        .ok_or_else(|| {
            "找不到 Windows SDK 库目录（kernel32.lib / ucrt.lib）；可通过 KONLINA_SDK_UM_LIB 与 KONLINA_SDK_UCRT_LIB 指定".into()
        })
}

#[cfg(target_os = "windows")]
fn msvc_candidates_from_install(install: &Path, arch: &str) -> Vec<(Vec<u64>, PathBuf)> {
    let mut out = Vec::new();
    let tools = install.join("VC").join("Tools").join("MSVC");
    let Ok(entries) = fs::read_dir(&tools) else { return out };
    for ent in entries.flatten() {
        let ver_dir = ent.path();
        let lib = ver_dir.join("lib").join(arch);
        if lib.join("vcruntime.lib").is_file() && lib.join("msvcrt.lib").is_file() {
            let key = version_key(&ent.file_name().to_string_lossy());
            out.push((key, lib));
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn find_msvc_lib_dir() -> Result<PathBuf, String> {
    if let Ok(d) = env::var("KONLINA_MSVC_LIB") {
        let p = PathBuf::from(d);
        if p.join("vcruntime.lib").is_file() && p.join("msvcrt.lib").is_file() {
            return Ok(p);
        }
        return Err(format!("KONLINA_MSVC_LIB 无效（缺少 vcruntime.lib/msvcrt.lib）：{}", p.display()));
    }
    let arch = windows_arch_dir();
    let mut installs: Vec<PathBuf> = Vec::new();

    // 1) vswhere 查询所有含 VC Tools 的实例（不依赖 VS 开发者命令行环境）
    for root in windows_roots() {
        let vswhere = root
            .join("Microsoft Visual Studio")
            .join("Installer")
            .join("vswhere.exe");
        if !vswhere.is_file() {
            continue;
        }
        if let Ok(out) = Command::new(&vswhere)
            .args([
                "-all",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output()
        {
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let line = line.trim();
                    if !line.is_empty() {
                        installs.push(PathBuf::from(line));
                    }
                }
            }
        }
    }
    // 2) 常见安装目录兜底扫描
    for root in windows_roots() {
        let vs_root = root.join("Microsoft Visual Studio");
        let Ok(entries) = fs::read_dir(&vs_root) else { continue };
        for year in entries.flatten() {
            let Ok(skus) = fs::read_dir(year.path()) else { continue };
            for sku in skus.flatten() {
                installs.push(sku.path());
            }
        }
    }
    let mut candidates: Vec<(Vec<u64>, PathBuf)> = Vec::new();
    for install in installs {
        candidates.extend(msvc_candidates_from_install(&install, arch));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
        .into_iter()
        .next()
        .map(|(_, p)| p)
        .ok_or_else(|| {
            "找不到 MSVC 库目录（vcruntime.lib/msvcrt.lib）；请安装 MSVC Build Tools 或设置 KONLINA_MSVC_LIB".into()
        })
}

#[cfg(target_os = "windows")]
fn find_windows_linker(msvc_lib: &Path) -> Result<LinkerTool, String> {
    if let Ok(p) = env::var("KONLINA_LINKER") {
        let exe = PathBuf::from(&p);
        if exe.is_file() {
            let mut prefix = Vec::new();
            if exe
                .file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case("rust-lld.exe"))
                .unwrap_or(false)
            {
                prefix = vec!["-flavor".into(), "link".into()];
            }
            return Ok(LinkerTool { exe, prefix });
        }
        return Err(format!("KONLINA_LINKER 指向的文件不存在：{}", p));
    }

    // 优先工具链自带的 lld-link / rust-lld
    for sysroot in candidate_sysroots() {
        for host in host_triples() {
            let base = sysroot.join("lib").join("rustlib").join(&host).join("bin");
            let lld_link = base.join("gcc-ld").join("lld-link.exe");
            if lld_link.is_file() {
                return Ok(LinkerTool { exe: lld_link, prefix: Vec::new() });
            }
            let rust_lld = base.join("rust-lld.exe");
            if rust_lld.is_file() {
                return Ok(LinkerTool {
                    exe: rust_lld,
                    prefix: vec!["-flavor".into(), "link".into()],
                });
            }
        }
    }
    // 回退 MSVC link.exe（从 msvc lib 目录推导）
    if let Some(ver_dir) = msvc_lib.parent().and_then(|p| p.parent()) {
        for host in ["Hostx64", "Hostx86"] {
            for arch in [windows_arch_dir(), "x64"] {
                let link = ver_dir.join("bin").join(host).join(arch).join("link.exe");
                if link.is_file() {
                    return Ok(LinkerTool { exe: link, prefix: Vec::new() });
                }
            }
        }
    }
    Err("找不到链接器：需要工具链自带的 lld-link/rust-lld，或设置 KONLINA_LINKER".into())
}

// ======================================================================
// Linux：lld + glibc CRT 启动对象定位
// ======================================================================

#[cfg(target_os = "linux")]
fn find_unix_lld() -> Result<LinkerTool, String> {
    if let Ok(p) = env::var("KONLINA_LINKER") {
        let exe = PathBuf::from(&p);
        if exe.is_file() {
            let mut prefix = Vec::new();
            if exe
                .file_name()
                .map(|n| n.to_string_lossy() == "rust-lld")
                .unwrap_or(false)
            {
                prefix = vec!["-flavor".into(), "gnu".into()];
            }
            return Ok(LinkerTool { exe, prefix });
        }
        return Err(format!("KONLINA_LINKER 指向的文件不存在：{}", p));
    }
    for sysroot in candidate_sysroots() {
        for host in host_triples() {
            let base = sysroot.join("lib").join("rustlib").join(&host).join("bin");
            let ld_lld = base.join("gcc-ld").join("ld.lld");
            if ld_lld.is_file() {
                return Ok(LinkerTool { exe: ld_lld, prefix: Vec::new() });
            }
            let rust_lld = base.join("rust-lld");
            if rust_lld.is_file() {
                return Ok(LinkerTool {
                    exe: rust_lld,
                    prefix: vec!["-flavor".into(), "gnu".into()],
                });
            }
        }
    }
    for name in ["ld.lld", "lld"] {
        if let Ok(path) = which_in_path(name) {
            return Ok(LinkerTool { exe: path, prefix: Vec::new() });
        }
    }
    Err("找不到链接器：需要 ld.lld/rust-lld，或设置 KONLINA_LINKER".into())
}

#[cfg(target_os = "linux")]
fn which_in_path(name: &str) -> Result<PathBuf, String> {
    let path = env::var_os("PATH").ok_or_else(|| "PATH 未设置".to_string())?;
    for dir in env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Ok(cand);
        }
    }
    Err(format!("PATH 中找不到 {}", name))
}

#[cfg(target_os = "linux")]
struct LinuxSystemObjects {
    crt1: PathBuf,
    crti: Option<PathBuf>,
    crtn: Option<PathBuf>,
    crtbegin: Option<PathBuf>,
    crtend: Option<PathBuf>,
    dynamic_linker: Option<PathBuf>,
    lib_dirs: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
fn linux_arch_triple() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64-linux-gnu"
    } else if cfg!(target_arch = "x86") {
        "i386-linux-gnu"
    } else {
        "x86_64-linux-gnu"
    }
}

#[cfg(target_os = "linux")]
fn find_in_dirs(names: &[&str], dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        for name in names {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn find_linux_system_objects() -> Result<LinuxSystemObjects, String> {
    let triple = linux_arch_triple();
    let mut dirs: Vec<PathBuf> = vec![
        PathBuf::from(format!("/usr/lib/{}", triple)),
        PathBuf::from(format!("/lib/{}", triple)),
        PathBuf::from("/usr/lib64"),
        PathBuf::from("/lib64"),
        PathBuf::from("/usr/lib"),
        PathBuf::from("/lib"),
    ];
    // gcc 附带目录（crtbegin.o / crtend.o / libgcc）
    for gcc_root in [
        PathBuf::from(format!("/usr/lib/gcc/{}", triple)),
        PathBuf::from("/usr/lib/gcc"),
    ] {
        if let Ok(entries) = fs::read_dir(&gcc_root) {
            let mut vers: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            vers.sort();
            vers.reverse();
            dirs.extend(vers);
        }
    }
    let crt1 = find_in_dirs(&["crt1.o", "Scrt1.o"], &dirs)
        .ok_or_else(|| "找不到 C 运行时启动对象 crt1.o（需要 glibc 开发包）".to_string())?;
    let crti = find_in_dirs(&["crti.o"], &dirs);
    let crtn = find_in_dirs(&["crtn.o"], &dirs);
    let crtbegin = find_in_dirs(&["crtbegin.o"], &dirs);
    let crtend = find_in_dirs(&["crtend.o"], &dirs);
    let loader_candidates: &[&str] = if cfg!(target_arch = "aarch64") {
        &["/lib/ld-linux-aarch64.so.1", "/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1"]
    } else if cfg!(target_arch = "x86") {
        &["/lib/ld-linux.so.2", "/lib/i386-linux-gnu/ld-linux.so.2"]
    } else {
        &["/lib64/ld-linux-x86-64.so.2", "/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2"]
    };
    let dynamic_linker = loader_candidates
        .iter()
        .map(|s| PathBuf::from(*s))
        .find(|p| p.exists());
    Ok(LinuxSystemObjects {
        crt1,
        crti,
        crtn,
        crtbegin,
        crtend,
        dynamic_linker,
        lib_dirs: dirs,
    })
}
