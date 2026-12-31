//! 构建脚本：用 SDK 的 rc.exe 把 res\vhdxtool.rc 编译成 .res 再交给链接器，
//! 这样 exe 才有图标、版本信息和“文件说明”。
//!
//! 找不到 rc.exe 时只打印警告并跳过，不能让构建失败——工具本身不依赖资源。

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("VHD1K_RC") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    // 常见位置：Windows Kits 各版本 x64\rc.exe，取版本号最大的一个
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
    // wgpu 的 gles 后端（eframe 把 wgpu 默认特性一起开了，关不掉）会通过
    // glutin_wgl_sys 静态链接 opengl32.dll，导致 exe 的导入表里必须有这个 DLL：
    // 在删了 opengl32.dll 的 WinPE 里双击就报“找不到 opengl32.dll，无法继续执行代码”。
    // 改成延迟加载：只有真去初始化 GL 时才需要它，而我们固定走 D3D12/Vulkan，
    // 不会碰 GL，于是 exe 在没有 opengl32.dll 的环境里也能启动。
    // 注意用 -bins 而不是全局 -arg：测试/示例目标里根本没有指向这些 DLL 的引用，
    // 全局下发会让链接器报 LNK4199「已忽略 /DELAYLOAD:…；未找到导入」。
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:opengl32.dll");
        // 同理：wgpu 的 D3D12 后端要 d3dcompiler_47 编译着色器，精简 PE 里未必有。
        // 延迟加载后 exe 仍能启动，缺这个 DLL 时只会走到“创建管线失败”，日志能看清原因。
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3dcompiler_47.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // bin 的单元测试链接产物时，未被用到的 GPU 代码会被链接器丢掉，
        // 于是这两个 DLL 在测试目标里没有任何导入，LNK4199 会抱怨一句。
        // 这个告警在测试目标上没有意义，只在测试链接里压掉，exe 不动。
        println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
    }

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
            println!("cargo:rustc-link-arg-bins={}", out.display());
        }
        Ok(s) => println!("cargo:warning=rc.exe 编译资源失败（{s}），跳过图标与版本资源"),
        Err(e) => println!("cargo:warning=无法执行 rc.exe（{e}），跳过图标与版本资源"),
    }
}