//! 轻量字符串混淆。
//!
//! 目的很朴素：让 `strings vhd1k.exe | findstr bcdedit` 这类一眼看穿的工具失效。
//! 做法是把字面量在**编译期**异或成字节数组，运行时再还原成 String——
//! 二进制里只剩一堆不可读字节，没有明文。
//!
//! 用法：`vhd_core::obf!("bcdedit.exe")`，返回 String。
//! 注意：这不是加密，只是抬高“扫字符串”的门槛；真正的防逆向得靠签名与商业壳。

/// 单字节异或密钥。改它会让已编译版本的所有混淆串失效（必须整体重编）。
const KEY: u8 = 0x5B;

/// 混淆数据的 KEY 版本（审查报告 R-10）。
///
/// `obf_data.rs` 由 `tools\gen-obf.ps1` 生成，脚本里有**自己的一份** KEY；
/// 两边不一致时，混淆串会被还原成乱码，表现为“注册表键/程序路径莫名其妙找不到”。
/// 生成文件里带一个用同一 KEY 编码的固定标记 `KEY_MARKER`，运行时解一下就知道对不对。
pub const KEY_VERSION: u8 = 1;

/// 标记原文，与 `tools\gen-obf.ps1` 里的 `$marker` 必须一致。
const MARKER_PLAIN: &str = "VHD1K";

/// 校验 `obf_data.rs` 里的标记能否用本文件的 KEY 正确还原。
///
/// 返回 false 说明生成脚本与 obf.rs 的 KEY 不一致（或版本标记被改坏），
/// 此时所有混淆串都不可信，应当提示用户重装/重新编版本，而不是继续跑。
pub fn key_ok() -> bool {
    let decoded = d(&crate::obf_data::KEY_MARKER);
    decoded == MARKER_PLAIN && crate::obf_data::KEY_VERSION == KEY_VERSION
}

/// 编译期把 `s` 异或成定长字节数组。
pub const fn encode<const N: usize>(s: &str) -> [u8; N] {
    let b = s.as_bytes();
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = b[i] ^ KEY;
        i += 1;
    }
    out
}

/// 运行时还原。
pub fn d(enc: &[u8]) -> String {
    let mut s = String::with_capacity(enc.len());
    for b in enc {
        s.push((b ^ KEY) as char);
    }
    s
}

/// 混淆字面量：`obf!("bcdedit.exe")` -> `String`。
#[macro_export]
macro_rules! obf {
    ($s:literal) => {{
        const N: usize = $s.len();
        const E: [u8; N] = $crate::obf::encode::<N>($s);
        $crate::obf::d(&E)
    }};
}

#[cfg(test)]
mod tests {
    #[test]
    fn roundtrip() {
        assert_eq!(crate::obf!("bcdedit.exe"), "bcdedit.exe");
        assert_eq!(crate::obf!(r"SYSTEM\CurrentControlSet"), r"SYSTEM\CurrentControlSet");
        assert_eq!(crate::obf!(""), "");
    }
}