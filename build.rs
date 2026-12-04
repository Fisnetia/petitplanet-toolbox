// 编译 res/app.rc 并链接到 exe
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    let root = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&root)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.exists())
        .collect();
    found.sort();
    found.pop()
}

fn main() {
    for f in ["res/app.rc", "res/app.manifest", "res/app.ico"] {
        println!("cargo:rerun-if-changed={}", f);
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("app.res");
    let rc = find_rc().expect("rc.exe not found under Windows Kits 10");
    let res_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("res");
    let status = Command::new(rc)
        .current_dir(&res_dir)
        .args(["/nologo", "/c65001", "/fo"])
        .arg(&out)
        .arg("app.rc")
        .status()
        .expect("failed to run rc.exe");
    assert!(status.success(), "rc.exe failed");
    println!("cargo:rustc-link-arg-bins={}", out.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
}
