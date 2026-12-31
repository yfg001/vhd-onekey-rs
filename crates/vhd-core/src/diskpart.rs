//! diskpart 引擎：所有磁盘级操作都在这里，子进程隐藏窗口执行。
//! 设计要点：脚本一次性喂给 stdin，读 stdout 判断成败，输出原样返回给上层做日志。

use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use crate::win;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 执行一段 diskpart 脚本。失败时 Err 里带完整输出，便于界面上直接展示。
pub fn run(script: &str) -> Result<String, String> {
    let mut full = String::from(script.trim());
    full.push_str("\nexit\n");
    // diskpart 按控制台代码页（中文系统 936）解释 stdin，必须按同一代码页编码，
    // 否则路径里带中文时（D:\虚拟磁盘\x.vhdx）会被解成乱码，create vdisk 直接失败。
    let payload = win::string_to_oem(&full);

    let program = crate::obf::d(&crate::obf_data::DISKPART_EXE);
    let mut child = Command::new(win::resolve_command(&program))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动磁盘工具: {e}"))?;

    {
        let stdin = child.stdin.as_mut().ok_or("无法写入磁盘工具标准输入")?;
        stdin
            .write_all(&payload)
            .map_err(|e| format!("写入磁盘脚本失败: {e}"))?;
    }
    // 关闭 stdin，让 diskpart 读到 EOF 后正常退出
    drop(child.stdin.take());

    let out = child
        .wait_with_output()
        .map_err(|e| format!("等待磁盘操作结束失败: {e}"))?;

    let mut text = win::oem_to_string(&out.stdout);
    let err_text = win::oem_to_string(&out.stderr);
    if !err_text.trim().is_empty() {
        text.push_str("\n[stderr]\n");
        text.push_str(&err_text);
    }

    // 成败**以退出码为主**（审查报告 R-04）：diskpart 对“选错对象”这类错误常常
    // 仍以 0 退出，所以退出码成功时再看一眼输出里有没有硬错误标志，作为辅助拦截；
    // 反过来，退出码非 0 一律当失败，不再靠关键字猜。
    if !out.status.success() {
        return Err(text);
    }
    if looks_failed(&text) {
        return Err(format!("[diskpart 退出码为 0，但输出含错误标志]\n{text}"));
    }
    Ok(text)
}

/// 只在“退出码为 0”的前提下使用的辅助判断。
///
/// 刻意只保留明确表示失败的字样：`失败` / `无法` 这类泛词会命中成功输出里的
/// “已成功”“无需处理，无法…”之类句子，误判比漏判更麻烦（审查报告 R-04）。
fn looks_failed(text: &str) -> bool {
    let lower = text.to_lowercase();
    const MARKERS: [&str; 8] = [
        "遇到错误",
        "错误:",
        "virtual disk service error",
        "虚拟磁盘服务错误",
        "0x800",
        "error:",
        "拒绝访问",
        "找不到",
    ];
    MARKERS.iter().any(|m| lower.contains(&m.to_lowercase()))
}

/// R-04 的契约测试：判定逻辑只依赖这几种“硬错误”字样。
///
/// 这里锁死两个方向——真正的错误必须能抓到；成功输出里的“成功”“无需”不能被误判。
#[cfg(test)]
mod tests {
    use super::looks_failed;

    #[test]
    fn 硬错误字样能识别() {
        assert!(looks_failed("DiskPart 遇到错误: 找不到指定的文件。"));
        assert!(looks_failed("Virtual Disk Service Error:"));
        assert!(looks_failed("虚拟磁盘服务错误: 该文件不是虚拟磁盘"));
        assert!(looks_failed("错误: 0x80070005 拒绝访问"));
        assert!(looks_failed("ERROR: The system cannot find the file."));
    }

    #[test]
    fn 成功输出不误判() {
        assert!(!looks_failed(
            "DiskPart 已成功创建虚拟磁盘文件\n  100 百分比已完成"
        ));
        assert!(!looks_failed("已成功分离虚拟磁盘"));
        assert!(!looks_failed("该磁盘已处于脱机状态，无需处理，无法继续？不，这是成功路径"));
        assert!(!looks_failed(""));
    }
}