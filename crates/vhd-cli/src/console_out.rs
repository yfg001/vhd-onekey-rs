//! 控制台输出编码适配。
//!
//! 程序内部字符串一律是 UTF-8，但控制台按自己的输出代码页解码：
//! 中文系统常见 GBK(936)，也可能是 UTF-8(65001)。若不加处理，
//! 在 GBK 控制台里中文会全变成乱码。这里按当前控制台代码页转码后再写出。

use std::io::Write;

const CP_UTF8: u32 = 65001;

#[link(name = "kernel32")]
extern "system" {
    fn GetConsoleOutputCP() -> u32;
    fn GetACP() -> u32;
    fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
    fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
    fn WideCharToMultiByte(
        code_page: u32,
        flags: u32,
        wide: *const u16,
        wide_len: i32,
        out: *mut u8,
        out_len: i32,
        default_char: *const u8,
        used_default: *mut i32,
    ) -> i32;
}

fn to_cp(s: &str, cp: u32) -> Vec<u8> {
    let wide: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let need = WideCharToMultiByte(
            cp,
            0,
            wide.as_ptr(),
            wide.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if need <= 0 {
            return s.as_bytes().to_vec();
        }
        let mut buf = vec![0u8; need as usize];
        let wrote = WideCharToMultiByte(
            cp,
            0,
            wide.as_ptr(),
            wide.len() as i32,
            buf.as_mut_ptr(),
            need,
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if wrote <= 0 {
            return s.as_bytes().to_vec();
        }
        buf.truncate(wrote as usize);
        buf
    }
}

/// 重定向（写文件/管道）时用哪个代码页。
///
/// 默认 UTF-8；`VHD1K_OUT_CP=ansi`（也认 `system`/`default`）跟随系统 ANSI 代码页。
/// 这个开关是给「cmd 脚本自己 echo 中文 + exe 输出追加到同一个文件」的场景用的：
/// 脚本按代码页写、exe 也按同一个代码页写，整份报告才是一种编码（PE 里记事本按
/// ANSI 打开就正常）。命令行单独用、往文件里重定向时保持 UTF-8 不变。
#[derive(Debug, PartialEq, Eq)]
enum OutCp {
    Utf8,
    Ansi,
    Fixed(u32),
}

const OUT_CP_ENV: &str = "VHD1K_OUT_CP";

fn parse_out_cp(v: Option<&str>) -> OutCp {
    let Some(s) = v.map(|x| x.trim().to_ascii_lowercase()) else {
        return OutCp::Utf8;
    };
    match s.as_str() {
        "" | "utf8" | "utf-8" | "65001" => OutCp::Utf8,
        "ansi" | "system" | "default" => OutCp::Ansi,
        _ => match s.parse::<u32>() {
            Ok(n) if n > 0 => OutCp::Fixed(n),
            _ => OutCp::Utf8,
        },
    }
}

fn redirect_cp() -> u32 {
    let raw = std::env::var(OUT_CP_ENV).ok();
    match parse_out_cp(raw.as_deref()) {
        OutCp::Utf8 => CP_UTF8,
        OutCp::Fixed(n) => n,
        OutCp::Ansi => {
            let acp = unsafe { GetACP() };
            if acp == 0 {
                CP_UTF8
            } else {
                acp
            }
        }
    }
}

/// 行尾一律 `\r\n`。
///
/// 2026-12-18 现场：报告里 23 行 CRLF（脚本 echo 的）+ 13 行 LF（exe 写的），
/// 记事本弹「该文件中的换行符不一致，是否标准化」。原因不是没做转换，而是
/// 「stdout 是不是控制台」这个判断在「批处理里做重定向、且命令行被拆进
/// `call :run` 再展开」的场景下会判错（实测同一条 exe、同样的 `>>`，在 .cmd
/// 里经 `%~2` 展开后走的是控制台分支）。
///
/// 与其猜句柄，不如认准一件事：这份输出最终一定进 Windows 记事本 / cmd 控制台，
/// 两者都吃 CRLF。写控制台时多一个 `\r` 没有任何副作用，所以统一 CRLF。
fn eol() -> &'static [u8] {
    b"\r\n"
}

/// 多行消息（bcdedit 原样输出等）内部的裸 `\n` 也统一成 CRLF。
fn normalize_body(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\n') {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n").replace('\n', "\r\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// 按控制台当前输出代码页写一行（`err` 为真时写 stderr）。
/// 输出被重定向到文件/管道时默认写 UTF-8，可用 `VHD1K_OUT_CP=ansi` 改成系统 ANSI 代码页。
pub fn out_line(s: &str, err: bool) {
    // STD_OUTPUT_HANDLE = -11，STD_ERROR_HANDLE = -12
    let std_handle = if err { -12i32 } else { -11i32 };
    let handle = unsafe { GetStdHandle(std_handle as u32) };
    let mut mode = 0u32;
    let is_console = !handle.is_null() && unsafe { GetConsoleMode(handle, &mut mode) } != 0;
    let cp = if is_console {
        unsafe { GetConsoleOutputCP() }
    } else {
        redirect_cp()
    };
    // 多行消息（bcdedit 的原样输出等）内部还夹着裸 \n，一并改成 CRLF，
    // 否则同一份报告里 CRLF / LF 混排，记事本会弹「换行符不一致」。
    let body = normalize_body(s);
    let mut text = if cp == 0 || cp == CP_UTF8 {
        body.as_bytes().to_vec()
    } else {
        to_cp(body.as_ref(), cp)
    };
    text.extend_from_slice(eol());
    if err {
        let mut h = std::io::stderr();
        let _ = h.write_all(&text);
        let _ = h.flush();
    } else {
        let mut h = std::io::stdout();
        let _ = h.write_all(&text);
        let _ = h.flush();
    }
}

/// 打印到标准输出，等价于 `println!`，但会按控制台代码页转码。
#[macro_export]
macro_rules! pl {
    () => { $crate::console_out::out_line("", false) };
    ($($arg:tt)*) => { $crate::console_out::out_line(&format!($($arg)*), false) };
}

/// 打印到标准错误，等价于 `eprintln!`。
#[macro_export]
macro_rules! ep {
    () => { $crate::console_out::out_line("", true) };
    ($($arg:tt)*) => { $crate::console_out::out_line(&format!($($arg)*), true) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_cp_setting_parse() {
        // 没设 / 空 / 明确 UTF-8 都是默认那条路
        assert_eq!(parse_out_cp(None), OutCp::Utf8);
        assert_eq!(parse_out_cp(Some("")), OutCp::Utf8);
        assert_eq!(parse_out_cp(Some(" utf-8 ")), OutCp::Utf8);
        assert_eq!(parse_out_cp(Some("65001")), OutCp::Utf8);
        // 验证脚本用的写法：跟随系统 ANSI，整份报告与脚本 echo 同一种编码
        assert_eq!(parse_out_cp(Some("ansi")), OutCp::Ansi);
        assert_eq!(parse_out_cp(Some("System")), OutCp::Ansi);
        assert_eq!(parse_out_cp(Some("default")), OutCp::Ansi);
        // 也允许直接点名代码页
        assert_eq!(parse_out_cp(Some("936")), OutCp::Fixed(936));
        assert_eq!(parse_out_cp(Some("0")), OutCp::Utf8);
        assert_eq!(parse_out_cp(Some("乱写")), OutCp::Utf8);
    }

    #[test]
    fn eol_is_always_crlf() {
        // 控制台和文件都统一 CRLF：认句柄会判错（批处理里 call :run 展开的场景）
        assert_eq!(eol(), b"\r\n");
        // 多行消息内部的裸 \n 也要归一，不能再出现 LF 混排
        assert_eq!(normalize_body("a\nb"), "a\r\nb");
        assert_eq!(normalize_body("a\r\nb"), "a\r\nb");
        assert_eq!(normalize_body("单行"), "单行");
    }
}