//! 构建脚本（命令行版）：同 vhd-gui，只为把图标与版本资源链进 vhd1k.exe。

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("VHD1K_RC") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut best: Option<(u64, PathBuf)> = None;
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let cand = e.path().join("x64").join("rc.exe");
            if !cand.is_file() {
                continue;
            }
            let score: u64 = e
                .file_name()
                .to_string_lossy()
                .split('.')
                .filter_map(|s| s.parse::<u64>().ok())
                .fold(0u64, |acc, n| acc * 1000 + n);
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, cand));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let res_dir = manifest.parent().unwrap().parent().unwrap().join("res");
    let rc_file = res_dir.join("vhdxtool.rc");
    println!("cargo:rerun-if-changed={}", rc_file.display());
    println!("cargo:rerun-if-changed={}", res_dir.join("vhdxtool.ico").display());
    println!("cargo:rerun-if-env-changed=VHD1K_RC");

    let Some(rc) = find_rc() else {
        println!("cargo:warning=未找到 rc.exe，跳过图标与版本资源");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("vhdxtool.res");
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&out)
        .arg(&rc_file)
        .current_dir(&res_dir)
        .status();
    match status {
        Ok(s) if s.success() && out.is_file() => {
            println!("cargo:rustc-link-arg={}", out.display());
        }
        Ok(s) => println!("cargo:warning=rc.exe 编译资源失败（{s}），跳过图标与版本资源"),
        Err(e) => println!("cargo:warning=无法执行 rc.exe（{e}），跳过图标与版本资源"),
    }
}