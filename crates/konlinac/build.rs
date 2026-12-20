//! 构建期记录 rustc 工具链信息（sysroot / host），供运行时直接定位随工具链附带的链接器
//! （rust-lld / lld-link）——运行时链接不再调用 rustc。

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RUSTC");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let sysroot = Command::new(&rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=KONLINA_RUST_SYSROOT={}", sysroot);
    let host = std::env::var("HOST").unwrap_or_default();
    println!("cargo:rustc-env=KONLINA_RUST_HOST={}", host);
}
