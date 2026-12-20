//! konlinac —— Konlina 编译器驱动。
//!
//! 默认把 `.kon` 源码编译并链接为原生可执行文件；
//! `--emit-obj` 只产出目标文件，`--check` 只做类型检查，`--tokens` 只输出词法单元。

use konlinac::{
    build_executable_file_with_config, check_file_with_config, compile_file_object_with_config,
};
use konlina_syntax::lexer::Lexer;
use konlina_syntax::LoaderConfig;
use std::process;
use std::{env, fs, path::PathBuf};

fn usage() {
    eprintln!(
        "用法: konlinac <file.kon> [-o <输出>] [--emit-obj] [--check] [--tokens] [--std <目录>]\n\
         \n\
         \x20 -o <path>     指定输出路径（默认：当前目录下 <文件名>.exe）\n\
         \x20 --emit-obj    只生成目标文件（不链接）\n\
         \x20 --tokens      仅输出词法单元，不做语法分析\n\
         \x20 --check       降级为 HIR 并运行 HM 类型推导\n\
         \x20 --std <dir>   指定 Konlina 标准库目录（含 mod.kon）\n\
         \x20 --help        显示帮助"
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    if args.iter().any(|a| a == "-h" || a == "--help") {
        usage();
        return;
    }

    let show_tokens = args.iter().any(|a| a == "--tokens");
    let do_check = args.iter().any(|a| a == "--check");
    let emit_obj = args.iter().any(|a| a == "--emit-obj");

    let mut out_path: Option<PathBuf> = None;
    let mut source: Option<String> = None;
    let mut std_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-o" {
            i += 1;
            match args.get(i) {
                Some(v) => out_path = Some(PathBuf::from(v)),
                None => {
                    eprintln!("-o 需要一个输出路径");
                    process::exit(1);
                }
            }
        } else if a == "--std" {
            i += 1;
            match args.get(i) {
                Some(v) => std_dir = Some(PathBuf::from(v)),
                None => {
                    eprintln!("--std 需要一个标准库目录");
                    process::exit(1);
                }
            }
        } else if a == "--tokens" || a == "--check" || a == "--emit-obj" {
            // 已在上面解析
        } else if a.starts_with('-') {
            eprintln!("未知选项：{}", a);
            usage();
            process::exit(1);
        } else {
            source = Some(a.clone());
        }
        i += 1;
    }

    let Some(path) = source else {
        usage();
        process::exit(1);
    };
    let loader_cfg = LoaderConfig { std_dir };

    let src = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("无法读取 {}: {}", path, e);
            process::exit(1);
        }
    };

    if show_tokens {
        let tokens = match Lexer::new(&src).tokenize() {
            Ok(t) => t,
            Err(e) => {
                eprintln!("词法错误 at {}: {}", e.span, e.message);
                process::exit(1);
            }
        };
        for t in &tokens {
            let lexeme = t.lexeme.replace('\n', "\\n").replace('\r', "\\r");
            println!("{:<20} {:<24} {}", lexeme, format!("{:?}", t.kind), t.span);
        }
        return;
    }

    if do_check {
        match check_file_with_config(std::path::Path::new(&path), &loader_cfg) {
            Ok(checked) => {
                for w in &checked.warnings {
                    eprintln!("{}", w);
                }
                println!("类型检查通过：{} 个函数", checked.functions.len());
                for f in &checked.functions {
                    println!("  {} : {:?}", f.name, f.scheme.ty);
                }
            }
            Err(e) => {
                eprintln!("{}", e);
                process::exit(1);
            }
        }
        return;
    }

    let stem = std::path::Path::new(&path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out");

    if emit_obj {
        let out = out_path.unwrap_or_else(|| PathBuf::from(format!("{}.o", stem)));
        match compile_file_object_with_config(std::path::Path::new(&path), &loader_cfg) {
            Ok(obj) => {
                if let Err(e) = fs::write(&out, obj) {
                    eprintln!("无法写入 {}: {}", out.display(), e);
                    process::exit(1);
                }
                println!("已生成目标文件 {}", out.display());
            }
            Err(e) => {
                eprintln!("{}", e);
                process::exit(1);
            }
        }
        return;
    }

    let default_ext = if cfg!(windows) { "exe" } else { "" };
    let out = out_path.unwrap_or_else(|| {
        if default_ext.is_empty() {
            PathBuf::from(stem)
        } else {
            PathBuf::from(format!("{}.{}", stem, default_ext))
        }
    });

    match build_executable_file_with_config(std::path::Path::new(&path), &out, &loader_cfg) {
        Ok(()) => println!("已生成可执行文件 {}", out.display()),
        Err(e) => {
            eprintln!("{}", e);
            process::exit(1);
        }
    }
}
