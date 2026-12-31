//! 一键把 Windows 装进 VHD。
//!
//! 流程（全部需要管理员）：
//!   1. 挂载安装源（ISO 用 Mount-DiskImage；也可以直接给 install.wim / install.esd）
//!   2. dism /Get-WimInfo 列出可选版本，选一个索引
//!   3. dism /Apply-Image 把映像应用到 VHD 卷
//!   4. bcdboot 把引导文件写到 ESP（UEFI）或活动分区（BIOS）
//!   5. 把 bcdboot 生成的那条（指向 W: 的）改成指向 VHD 文件，UEFI 下补 winload.efi
//!
//! 为什么不直接“部署完就完事”：BCD 里的 device 必须写成
//! `vhd=[C:]\dir\x.vhdx`，固件/启动管理器才会自己去挂 VHD；
//! bcdboot 只会写 `partition=W:`，W: 一旦卸载就指不到东西。

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use vhd_core::win;

use crate::{add_vhd_entry, delete, dump_all, ensure_admin, point_to_vhd, repair_boot, set_description, Error, Result};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 装完写进 `{bootmgr}` 的菜单倒计时（秒）。首次进系统时 Windows 会把它复位成 30，
/// 所以还要靠 `SetupComplete.cmd` 在进桌面时再写一遍。
const MENU_TIMEOUT: u32 = 6;

/// 装 Windows 的硬门槛，按“可用 MB”判：低于它直接拦下。
///
/// 为什么是 10 GB 减 512 MB：用户建 10 GB 的 VHDX，分区格式化后只剩 ~10239 MB
/// （9.99 GB），直接按 10 GB 判会把“刚好建 10 GB”误拦——2026-12-17 14:14 现场就踩了。
pub const MIN_FREE_MB: u64 = 10 * 1024 - 512;

/// 建议值：低于它只打黄字警告（能装，但余量紧），不拦。
/// 同样留 512 MB 容差：建 25 GB 的 VHDX 分区后是 25599 MB，正好卡在 25*1024 下面。
pub const RECOMMEND_FREE_MB: u64 = 25 * 1024 - 512;

/// 安装源里的一个版本（对应 install.wim 的一个索引）。
#[derive(Clone, Debug)]
pub struct SourceImage {
    pub index: u32,
    pub name: String,
    pub description: String,
}

/// 一次“装进 VHD”的完整意图。
#[derive(Clone, Debug)]
pub struct InstallOptions {
    /// 目标 VHD（已创建、已分区格式化、已分配盘符）
    pub vhd: PathBuf,
    /// VHD 当前挂载到的盘符
    pub win_letter: char,
    /// 安装源：ISO 文件，或 install.wim / install.esd，或包含 sources 的目录
    pub source: PathBuf,
    /// 版本索引（install.wim 的序号）
    pub index: u32,
    /// 是否按 UEFI 写引导
    pub uefi: bool,
    /// ESP 盘符，None 表示自动找
    pub esp: Option<char>,
    /// 菜单里显示的描述
    pub description: String,
    /// 装完是否立即对离线系统做“防止占满”（关休眠/快速启动/系统还原、页面文件改到数据盘）
    pub tune: bool,
    /// 宿主是 Win7（6.1）引导环境时，是否自动把引导链组件从 VHDX 里补齐（见 [`crate::legacy`]）。
    /// 默认开。只在 WinPE 里生效；非 PE / 非 Win7 宿主时自动跳过。
    pub win7_compat: bool,
}

impl InstallOptions {
    pub fn new(vhd: impl Into<PathBuf>, win_letter: char, source: impl Into<PathBuf>) -> Self {
        let vhd = vhd.into();
        // 空表示“自动”：install() 会拿映像的版本名（Windows 10 / Windows 11）拼菜单名
        let description = String::new();
        Self {
            vhd,
            win_letter,
            source: source.into(),
            index: 1,
            uefi: win::is_uefi(),
            esp: None,
            description,
            tune: true,
            win7_compat: true,
        }
    }
}

/// 挂载中的 ISO。离开作用域自动卸载，异常/提前返回也不会把盘符留在系统里。
pub struct IsoMount {
    iso: PathBuf,
    pub letter: char,
}

impl Drop for IsoMount {
    fn drop(&mut self) {
        let _ = dismount_iso(&self.iso);
    }
}

/// 挂 ISO 并带着自动卸载的守卫返回。
///
/// 调用方（CLI / GUI / install 主流程）一律用这个而不是裸 `mount_iso`：
/// 中间任何一步 `?` 提前返回都能把 ISO 卸掉，不然盘符会一直挂在那儿。
pub fn mount_iso_guard(iso: &Path) -> Result<IsoMount> {
    let letter = mount_iso(iso)?;
    Ok(IsoMount {
        iso: iso.to_path_buf(),
        letter,
    })
}

fn ps(script: &str) -> Result<String> {
    let out = Command::new(win::resolve_command("powershell.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| Error::Run(format!("无法调用 PowerShell：{e}")))?;
    let text = win::oem_to_string(&out.stdout);
    let err = win::oem_to_string(&out.stderr);
    if !out.status.success() {
        return Err(Error::Failed(format!("{text}{err}\n（脚本：{script}）")));
    }
    Ok(text)
}

fn ps_quote(p: &Path) -> String {
    p.to_string_lossy().replace('\'', "''")
}

/// 挂载 ISO 并返回其盘符（等卷挂上来，最多约 10 秒）。
///
/// 先走 VirtDisk（`win::mount_iso`，纯 Win32）；只有它失败才退回 PowerShell 的
/// `Mount-DiskImage`。2026-12-17 现场：那台精简 PE 没有 PowerShell，而老实现只有
/// PowerShell 一条路，于是 `[失败] 无法调用 PowerShell：program not found`，
/// 原版 Windows ISO 里的 install.esd 完全读不出来。
pub fn mount_iso(iso: &Path) -> Result<char> {
    if !iso.is_file() {
        return Err(Error::Failed(format!("找不到 ISO：{}", iso.display())));
    }
    let native_err = match win::mount_iso(iso) {
        Ok(letter) => return Ok(letter),
        Err(e) => e,
    };
    let q = ps_quote(iso);
    let script = format!(
        "$p='{q}'; Mount-DiskImage -ImagePath $p -PassThru | Out-Null; \
         for ($i=0; $i -lt 20; $i++) {{ \
           $l = (Get-DiskImage -ImagePath $p | Get-Volume).DriveLetter; \
           if ($l) {{ $l; break }}; Start-Sleep -Milliseconds 500 }}"
    );
    let text = match ps(&script) {
        Ok(t) => t,
        Err(e) => {
            return Err(Error::Failed(format!(
                "挂不上这个 ISO：{native_err}；改用 PowerShell 也不行（{e}）。\n\
                 这台 PE 里很可能没有 PowerShell。应急办法：把 ISO 里的 \
                 sources\\install.wim（或 install.esd）解压出来，直接选它当安装源。"
            )))
        }
    };
    let letter = text
        .trim()
        .chars()
        .next()
        .ok_or_else(|| Error::Failed("ISO 挂上了但拿不到盘符".to_string()))?;
    if !letter.is_ascii_alphabetic() {
        return Err(Error::Failed(format!("ISO 盘符异常：{text:?}")));
    }
    Ok(letter.to_ascii_uppercase())
}

/// 卸载 ISO。
pub fn dismount_iso(iso: &Path) -> Result<()> {
    if win::dismount_iso(iso).is_ok() {
        return Ok(());
    }
    let q = ps_quote(iso);
    let script = format!("Dismount-DiskImage -ImagePath '{q}' -ErrorAction SilentlyContinue | Out-Null");
    let _ = ps(&script);
    Ok(())
}

/// 装镜像的搜索根：ISO 挂上了就用挂载盘符的根，否则用源路径本身。
///
/// 单独抽出来是为了让「挂了 ISO 却还按 ISO 文件路径去找装镜像」这种错误在类型层面
/// 不可能再发生 —— 调用方必须显式说明有没有挂载、挂在哪个字母（2026-12-18 35.1 现场）。
pub fn search_root_for(source: &Path, mounted: Option<char>) -> PathBuf {
    match mounted {
        Some(letter) => PathBuf::from(format!("{}:\\", letter.to_ascii_uppercase())),
        None => source.to_path_buf(),
    }
}

/// 在安装源里找 install 映像：`sources\install.wim / .esd`，分卷的 `install.swm`。
pub fn find_image_file(source: &Path) -> Option<PathBuf> {
    if source.is_file() {
        let ext = source
            .extension()
            .map_or_default(|e| e.to_string_lossy().to_ascii_lowercase());
        if matches!(ext.as_str(), "wim" | "esd" | "swm") {
            return Some(source.to_path_buf());
        }
        return None; // ISO / 其它文件交给上层先挂载
    }
    // 目录：本身可能是 sources，也可能是 ISO 根
    let candidates = [
        source.join("sources"),
        source.to_path_buf(),
    ];
    for dir in &candidates {
        for name in ["install.wim", "install.esd", "install.swm"] {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    // 再退一层：第三方合盘 / 精简版镜像常把装镜像直接放在根或 sources 下，
    // 名字也不叫 install.*（例如「雨晨 Windows 11 IoT 企业版 26H1 极简增强版.esd」）。
    // 这里按扩展名兜底：先认名字以 install 打头的；否则排除 boot.* 后只剩一个就用它。
    for dir in &candidates {
        let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && has_image_ext(p))
            .collect();
        all.sort();
        if let Some(p) = all.iter().find(|p| stem_has_prefix(p, "install")) {
            return Some(p.clone());
        }
        let mut rest = all.into_iter().filter(|p| !stem_has_prefix(p, "boot"));
        if let (Some(only), None) = (rest.next(), rest.next()) {
            return Some(only);
        }
    }
    None
}

fn has_image_ext(p: &Path) -> bool {
    let ext = p
        .extension()
        .map_or_default(|e| e.to_string_lossy().to_ascii_lowercase());
    matches!(ext.as_str(), "wim" | "esd" | "swm")
}

fn stem_has_prefix(p: &Path, prefix: &str) -> bool {
    p.file_stem()
        .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().starts_with(prefix))
}

/// 解析 `dism /Get-WimInfo` 的版本列表。
pub fn parse_wim_info(text: &str) -> Vec<SourceImage> {
    let mut out: Vec<SourceImage> = Vec::new();
    let mut cur: Option<SourceImage> = None;
    for line in text.lines() {
        let line = line.trim_start();
        let (key, val) = match line.split_once(':') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
            None => continue,
        };
        let is_index = key == "索引" || key == "index";
        let is_name = key == "名称" || key == "name";
        let is_desc = key == "描述" || key == "description";
        if is_index {
            if let Some(c) = cur.take() {
                out.push(c);
            }
            if let Ok(n) = val.parse::<u32>() {
                cur = Some(SourceImage {
                    index: n,
                    name: String::new(),
                    description: String::new(),
                });
            }
        } else if is_name {
            if let Some(c) = cur.as_mut() {
                c.name = val;
            }
        } else if is_desc {
            if let Some(c) = cur.as_mut() {
                c.description = val;
            }
        }
    }
    if let Some(c) = cur.take() {
        out.push(c);
    }
    out
}

/// 读映像里可选的版本列表。
pub fn wim_info(wim: &Path) -> Result<Vec<SourceImage>> {
    let out = Command::new(win::resolve_command("dism.exe"))
        .args([
            "/English",
            "/Get-WimInfo",
            &format!("/WimFile:{}", wim.display()),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| Error::Run(format!("无法调用 dism：{e}")))?;
    let text = win::oem_to_string(&out.stdout) + &win::oem_to_string(&out.stderr);
    if !out.status.success() {
        return Err(Error::Failed(format!(
            "dism 读不了这个映像：\n{}",
            text.trim()
        )));
    }
    let v = parse_wim_info(&text);
    if v.is_empty() {
        return Err(Error::Failed(format!(
            "dism 没有列出任何版本：\n{}",
            text.trim()
        )));
    }
    Ok(v)
}

/// 把映像应用到目标卷。边跑边把进度百分比回调出去（dism 的进度条带 \r）。
pub fn apply_image(
    wim: &Path,
    index: u32,
    target: char,
    progress: &mut dyn FnMut(String),
) -> Result<()> {
    let apply_dir = format!("{target}:\\");
    let mut child = Command::new(win::resolve_command("dism.exe"))
        .args([
            "/English",
            "/Apply-Image",
            &format!("/ImageFile:{}", wim.display()),
            &format!("/Index:{index}"),
            &format!("/ApplyDir:{apply_dir}"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Run(format!("无法调用 dism：{e}")))?;

    let mut stream = child.stdout.take();
    // dism 的报错全走 stderr。管道没人读、缓冲区（约 4KB）写满后 dism 会阻塞在写上，
    // 表现为“应用映像卡在某个百分比再也不动”。这里另起线程把 stderr 读干净。
    let err_reader = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut s: Vec<u8> = Vec::new();
            let _ = std::io::Read::read_to_end(&mut e, &mut s);
            win::oem_to_string(&s)
        })
    });
    let mut buf = [0u8; 4096];
    let mut acc: Vec<u8> = Vec::new();
    let mut last_pct: i32 = -10;
    // 审查报告 R-09：以前只留最后一行非进度输出，dism 失败时那行往往被后续
    // 无意义行覆盖，报错就变成“失败：<空>”。改为保留最后 20 行，并记录是否
    // 真的解析到过进度，便于在“没进度但成功/失败”时给出可读说明。
    let mut tail_lines: Vec<String> = Vec::new();
    let mut saw_progress = false;

    while let Some(s) = stream.as_mut() {
        let n = match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' {
                let line = win::oem_to_string(&acc);
                acc.clear();
                let t = line.trim().to_string();
                if t.is_empty() {
                    continue;
                }
                if let Some(p) = percent_of(&t) {
                    // 进度条每 1% 一行，只按 10% 粒度往外报，避免刷屏
                    saw_progress = true;
                    if p - last_pct >= 10 {
                        last_pct = p;
                        progress(format!("[进度] 应用映像 {p}%"));
                    }
                } else {
                    tail_lines.push(t);
                    if tail_lines.len() > 20 {
                        tail_lines.remove(0);
                    }
                }
            } else {
                acc.push(b);
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| Error::Run(format!("等待 dism 结束失败：{e}")))?;
    let err_text = err_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    if !status.success() {
        let detail = if !err_text.is_empty() {
            err_text
        } else if !tail_lines.is_empty() {
            tail_lines.join("\n")
        } else {
            format!("退出码 {:?}，dism 没有任何可读输出", status.code())
        };
        return Err(Error::Failed(format!("dism 应用映像失败：{detail}")));
    }
    if !saw_progress {
        // 成功但一条进度都没解析到（dism 语言/输出格式变了）：把实际输出留下来便于排查，
        // 但不判失败 —— 文件确实已经写进去了。
        progress(format!(
            "[提示] 没解析到进度条（dism 输出格式可能不同），最后的输出：{}",
            if tail_lines.is_empty() {
                "（无）".to_string()
            } else {
                tail_lines.join(" / ")
            }
        ));
    }
    progress("[进度] 应用映像 100%".to_string());
    Ok(())
}

/// 从 `[==========  45.0%  ]` 里取 45。
fn percent_of(line: &str) -> Option<i32> {
    let p = line.find('%')?;
    let before = &line[..p];
    let start = before
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map_or(0, |i| i + 1);
    before[start..].trim().parse::<f64>().ok().map(|v| v as i32)
}

/// 目标卷上是否已经有系统（避免覆盖装好的系统）。
pub fn has_windows(letter: char) -> bool {
    PathBuf::from(format!("{letter}:\\Windows\\System32\\ntoskrnl.exe")).is_file()
}

/// 目标卷可用空间（MB）。
fn volume_free_mb(letter: char) -> Option<u64> {
    let root = format!("{letter}:\\");
    win::volume_info(&root).map(|v| v.free_bytes / (1024 * 1024))
}

/// 卷总容量比 VHD 虚拟大小小 512 MB 以上 → 这个盘符挂的不是这个 VHD。
///
/// 2026-12-17 14:13 现场：文件位置填的是 12 GB 的 `E:\vhd\win10ltsb.vhdx`，
/// 盘符那格还留着上一次建 10 GB 盘时用的 `W:`，于是照旧往 10 GB 那个盘里装、报空间不足。
/// 分区表和对齐会吃掉几十 MB，所以留 512 MB 容差；真差 2 GB 这种一眼就是挂错盘。
pub fn volume_too_small(vol_total: u64, vhd_size: u64) -> bool {
    vhd_size > 0 && vol_total.saturating_add(512 << 20) < vhd_size
}

fn is_system_letter(letter: char) -> bool {
    std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.chars().next())
        .is_some_and(|c| c.eq_ignore_ascii_case(&letter))
}

// ---------------------------------------------------------------------------
// 首次进系统把菜单倒计时写回去（2026-12-17 13:59 现场取证）
//
// 现场：装完重启，菜单 6 秒走完进系统，转圈过程中 Windows 自动重启一次，
// 第二次菜单的倒计时又变成 30 秒。在 VHD 系统里 `bcdedit /enum {bootmgr}` 看到：
//   default {current}（原来是显式 GUID）、resumeobject 换成了 VHD 条目、
//   timeout 30，但 displaybootmenu 仍是我们写的 Yes。
// 结论：离线写进去的 6 秒只对“装上后这一次启动”有效，Windows 自己在首次启动
// （specialize→oobe 阶段）把默认项改成本机、顺手把 timeout 复位成 30。
//
// 对策：往离线镜像里放 `C:\Windows\Setup\Scripts\SetupComplete.cmd`——Windows 在
// 首次进桌面之前以 SYSTEM 权限跑一次它，把 timeout / displaybootmenu 再写一遍。
// 脚本内容保持纯 ASCII，避免 cmd 在 OEM 代码页下把中文 rem 弄乱。
// ---------------------------------------------------------------------------

/// 用来判断某个 SetupComplete.cmd 是不是本工具写过的标记。
const FIRST_BOOT_MARK: &str = "added by VHD(X) Tool";

fn first_boot_menu_script(timeout: u32) -> String {
    format!(
        "@echo off\r\n\
         rem ---- added by VHD(X) Tool {ver} ----\r\n\
         rem Windows resets bootmgr timeout to 30 on its first boot; put the menu settings back.\r\n\
         bcdedit /set {{bootmgr}} displaybootmenu yes >nul 2>&1\r\n\
         bcdedit /set {{bootmgr}} timeout {timeout} >nul 2>&1\r\n",
        ver = env!("CARGO_PKG_VERSION")
    )
}

/// 把首次启动脚本并进已有的 SetupComplete.cmd。
/// 已有的文件里已经有本工具的段就返回 `None`（不重复写）。
fn merge_first_boot(old: Option<&[u8]>, script: &str) -> Option<Vec<u8>> {
    match old {
        None => Some(script.as_bytes().to_vec()),
        Some(b) if String::from_utf8_lossy(b).contains(FIRST_BOOT_MARK) => None,
        Some(b) => {
            let mut out = b.to_vec();
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(script.as_bytes());
            Some(out)
        }
    }
}

fn write_first_boot_menu(w: char, timeout: u32, log: &mut Vec<String>) -> std::io::Result<()> {
    let dir = PathBuf::from(format!("{w}:\\Windows\\Setup\\Scripts"));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("SetupComplete.cmd");
    let old = std::fs::read(&path).ok();
    let existed = old.is_some();
    match merge_first_boot(old.as_deref(), &first_boot_menu_script(timeout)) {
        None => log.push(format!(
            "[菜单] {} 里已有本工具的倒计时回写段，跳过",
            path.display()
        )),
        Some(bytes) => {
            std::fs::write(&path, bytes)?;
            log.push(format!(
                "[菜单] {}首次启动脚本 {}：Windows 首次进系统会把倒计时复位成 30 秒，\
                 进桌面时由它写回 {timeout} 秒",
                if existed { "已在" } else { "已放入" },
                path.display()
            ));
        }
    }
    Ok(())
}

/// 一键安装主流程。
pub fn install(
    opt: &InstallOptions,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<String> {
    ensure_admin()?;
    let w = opt.win_letter.to_ascii_uppercase();

    precheck(opt, w, log)?;
    // 安装源要活到应用映像结束（ISO 靠 Drop 卸载），所以整个 Source 留在本函数里
    let src = resolve_source(opt, log, progress)?;
    let sys_name = apply_and_slim(opt, w, &src.wim, log, progress)?;
    let esp = write_boot(opt, w, log, progress)?;
    let desc = point_and_menu(opt, w, esp, &sys_name, log, progress)?;
    Ok(format!(
        "Windows 已装进 {}，菜单描述「{desc}」",
        opt.vhd.display()
    ))
}

// 0.6.55：原来是一个 540 行的 install()，按“前置校验 / 安装源 / 应用映像+瘦身 / 写引导 / 启动项+菜单”
// 切成五段。切的时候只搬代码、不碰日志文案——现场验收日志（docs\76 §6 那份 132 行）能逐行对照。
// 顺序即依赖：后者都假设前者已通过。

/// 第一阶段：前置校验。VHD 在不在、盘符能不能装、卷够不够大、里面有没有旧系统。
/// 只写日志和可能报错，不碰引导，也不改任何东西。
fn precheck(opt: &InstallOptions, w: char, log: &mut Vec<String>) -> Result<()> {
    // ---- 前置校验 ----
    // 装了 PE 的 U 盘根上也有 bootmgr 与 \Boot\BCD，固件有可能先看到它；工具再把它那份
    // BCD 当成本机存储来写，进系统就是 `BCD: File is not system store`（2026-12-18 现场）。
    for (c, what) in crate::removable_boot_media() {
        log.push(format!(
            "[警告] {c}: 是可移动介质，上面也有引导文件（{what}）：固件可能从它启动，\
             启动项就可能写进 U 盘那份 BCD，进系统后报「BCD: File is not system store」。\
             建议先拔掉 U 盘 / 移动硬盘再装。"
        ));
    }
    if !opt.vhd.is_file() {
        return Err(Error::Failed(format!("找不到 VHD：{}", opt.vhd.display())));
    }
    if is_system_letter(w) {
        return Err(Error::Failed(format!(
            "{w}: 是当前运行的系统盘，不能把系统装进去"
        )));
    }
    let root = format!("{w}:\\");
    // VHD 可能没挂上（比如重启过），顺手挂一下，别让用户自己去“挂载与空间”页折腾
    if !Path::new(&root).exists() {
        log.push(format!("{w}: 还没挂载，正在挂载 {}", opt.vhd.display()));
        vhd_core::attach(&opt.vhd, false, Some(w), log)
            .map_err(|e| Error::Failed(format!("挂载 {} 失败：{e}", opt.vhd.display())))?;
        if !Path::new(&root).exists() {
            return Err(Error::Failed(format!(
                "挂载后仍然没有 {w}:，请确认 VHD 已分区并格式化（创建磁盘页勾选“建分区”）"
            )));
        }
    }
    let vol = win::volume_info(&root)
        .ok_or_else(|| Error::Failed(format!("{w}: 打不开，VHD 可能没挂载或没格式化")))?;
    // 2026-12-17 14:13 现场教训：10 GB 的盘占着 W:，新建的 12 GB 因为 assign 同一个盘符
    // 失败而没拿到盘符，用户以为在给 12 GB 装，其实一直往 W:（10 GB）里装。
    // 所以安装一开始就把「装的是哪个文件、哪个盘符、多大余量」写进日志，一眼能对。
    log.push(format!(
        "[检查] 安装目标：{} → {w}:（{}，可用 {:.2} GB）",
        opt.vhd.display(),
        vol.fs_name,
        vol.free_bytes as f64 / 1024f64.powi(3)
    ));
    if !vol.fs_name.eq_ignore_ascii_case("NTFS") {
        return Err(Error::Failed(format!(
            "{w}: 是 {}，Windows 只能装在 NTFS 上",
            vol.fs_name
        )));
    }
    // 装之前先确认「这个盘符上挂的确实是你选的那个 VHD」（2026-12-17 现场踩过的坑）。
    if let Ok(info) = vhd_core::vhd_info(&opt.vhd) {
        if volume_too_small(vol.total_bytes, info.size) {
            return Err(Error::Failed(format!(
                "{w}: 上的卷只有 {:.2} GB，但 {} 的虚拟大小是 {:.2} GB ——\
                 {w}: 挂的不是这个 VHD，多半是上一个盘还占着这个盘符。\n\
                 请换一个盘符再装，或先到「挂载/空间」把占用的那个卸载。",
                vol.total_bytes as f64 / 1024f64.powi(3),
                opt.vhd.display(),
                info.size as f64 / 1024f64.powi(3)
            )));
        }
    }
    if let Some(free_mb) = volume_free_mb(w) {
        // 2026-12-17 用户定的口径：硬门槛 10 GB，10~25 GB 只给黄字警告（能装，但余量紧）。
        // 之后现场又补一条：建 10 GB 的 VHDX 分区后只剩 9.99 GB，按 10 GB 硬判会误拦，
        // 所以门槛按 MB 算并留 512 MB 容差（见 MIN_FREE_MB 的注释）。
        let free = free_mb as f64 / 1024.0;
        if free_mb < MIN_FREE_MB {
            return Err(Error::Failed(format!(
                "{vhd}（{w}:）只剩 {free:.2} GB 可用，装 Windows 至少要 10 GB 的 VHD\
                 （分区格式化后可用会略小）。\n\
                 如果你选的是更大的 VHD，说明 {w}: 上挂的是**另一个** VHD ——\
                 盘符被占了，请换一个盘符再装（或先在「挂载/空间」卸载占用的那个）。",
                vhd = opt.vhd.display()
            )));
        }
        if free_mb < RECOMMEND_FREE_MB {
            log.push(format!(
                "[警告] {w}: 只剩 {free:.2} GB 可用，够装 Windows（10 GB 的 VHD 就行），\
                 但装完余量很紧、装系统更新容易失败，建议把 VHD 建到 25 GB 以上"
            ));
        }
    }
    if has_windows(w) {
        log.push(format!(
            "[警告] {w}: 里已经有 Windows，接下来的应用会覆盖其中的系统文件"
        ));
    }
    log.push(format!(
        "目标：{w}:（{}，可用 {:.1} GB）",
        vol.fs_name,
        vol.free_bytes as f64 / 1024f64.powi(3)
    ));
    Ok(())
}

/// 第二阶段：解析安装源。ISO 挂载（守卫由调用方持有）、目录/单文件两种入口都归一成 search_root。
struct Source {
    /// ISO 挂载守卫：Drop 时卸载。**必须活到应用映像结束**。
    _guard: Option<IsoMount>,
    /// 找到的装镜像（install.wim / install.esd / *.swm）
    wim: PathBuf,
}

fn resolve_source(
    opt: &InstallOptions,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<Source> {
    // ---- 安装源 ----
    let mut guard: Option<IsoMount> = None;
    let mut mounted_letter: Option<char> = None;
    let src_is_file = opt.source.is_file();
    if src_is_file && find_image_file(&opt.source).is_none() {
        progress(format!("[1/5] 挂载安装源 {}", opt.source.display()));
        let g = mount_iso_guard(&opt.source)?;
        let letter = g.letter;
        log.push(format!(
            "已挂载 ISO：{} -> {letter}:",
            opt.source.display()
        ));
        mounted_letter = Some(letter);
        guard = Some(g);
    }
    let search_root = search_root_for(&opt.source, mounted_letter);
    if mounted_letter.is_some() {
        log.push(format!("安装源根：{}", search_root.display()));
    }
    // 挂载守卫不在这里落地：随 Source 返回给 install()，活到应用映像结束
    // （ISO 的卸载靠 Drop，提前 drop 会让 dism 读不到 install.wim）。

    // 2026-12-18 修（现场 35.1 失败）：装镜像一律去 `search_root` 里找。
    // 旧写法在 source 是文件（ISO）时仍然拿 ISO 路径去 find_image_file，而对文件
    // 只认 .wim/.esd/.swm，必然返回 None —— 现场表现就是「已挂载 ISO：… -> H:」
    // 紧接着「安装源里找不到装镜像：D:\…\xxx.iso」。三种入口分别对应：
    //   目录            → search_root 就是该目录（不变）
    //   单个 .wim/.esd  → 不挂载，search_root 就是该文件（不变）
    //   ISO             → search_root 是挂载出来的 `H:\`
    let wim = find_image_file(&search_root).ok_or_else(|| {
        // 挂过 ISO 时把挂载盘符一起报出来，现场一看就知道是「挂上了但里面没有装镜像」
        let hint = if mounted_letter.is_some() {
            format!(
                "；ISO 已挂载到 {}，但那里没有可用的装镜像",
                search_root.display()
            )
        } else {
            String::new()
        };
        Error::Failed(format!(
            "安装源里找不到装镜像：{}{hint}（认 sources\\install.wim|esd，\
             也认目录里唯一的 *.wim/*.esd/*.swm）",
            opt.source.display()
        ))
    })?;
    log.push(format!("安装映像：{}", wim.display()));
    Ok(Source {
        _guard: guard,
        wim,
    })
}

/// 第三阶段：检查映像版本、应用到 VHD 卷、装完立刻做离线瘦身。
/// 返回菜单里要用的系统名（映像名或 --desc）。
fn apply_and_slim(
    opt: &InstallOptions,
    w: char,
    wim: &Path,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<String> {
    // ---- 应用映像 ----
    progress("[2/5] 检查映像版本".to_string());
    let infos = wim_info(wim)?;
    let pick = infos
        .iter()
        .find(|i| i.index == opt.index)
        .ok_or_else(|| {
            Error::Failed(format!(
                "映像里没有索引 {}，可选：{}",
                opt.index,
                infos
                    .iter()
                    .map(|i| format!("{}={}", i.index, i.name))
                    .collect::<Vec<_>>()
                    .join("，")
            ))
        })?;
    log.push(format!(
        "将安装：{}（索引 {}，{}）",
        pick.name, pick.index, pick.description
    ));

    // 菜单名里的系统名：优先用映像的版本名（`Windows 10 企业版 2016 长期服务版` → `Windows 10`），
    // 这样菜单里是 `Windows 10 VHDX [win11.vhdx]` 而不是光秃秃的 `Windows VHDX [...]`；
    // 命令行用 --desc 指定过就尊重用户的写法。
    let sys_name = if opt.description.trim().is_empty() {
        crate::windows_short_name(&pick.name)
    } else {
        opt.description.clone()
    };

    progress(format!("[3/5] 应用映像到 {w}:（这一步最久，20~40 分钟）"));
    apply_image(wim, opt.index, w, progress)?;
    log.push("映像应用完成".to_string());

    // ---- 防止占满（0.6.14）：直接改离线系统自己的注册表，失败只告警不中断 ----
    if opt.tune {
        progress(
            "[瘦身] 禁止挂载撑满 + 关休眠/快速启动/系统还原 + 页面文件改到数据盘（按内存算）"
                .to_string(),
        );
        match vhd_core::tune_offline(w, log) {
            Ok(()) => {}
            Err(e) => log.push(format!("[警告] 离线瘦身未完成：{e}（不影响安装）")),
        }
    }
    Ok(sys_name)
}

/// 第四阶段：写引导文件（bcdboot → bootsect → 必要时补齐 Win7 宿主的引导链）。
/// 返回引导写到了哪个分区（ESP 或活动分区），第五阶段要用它找 BCD。
fn write_boot(
    opt: &InstallOptions,
    w: char,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<Option<char>> {
    // ---- 引导 ----
    progress("[4/5] 写引导文件".to_string());
    let stable_drive = opt
        .vhd
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_string_lossy().chars().next());
    if let Some(d) = stable_drive {
        if d.is_ascii_alphabetic() && !PathBuf::from(format!("{d}:\\")).exists() {
            log.push(format!(
                "[警告] VHD 所在盘 {d}: 在引导环境里可能不是同一个盘符，引导会按卷定位（locate），一般能自动纠正"
            ));
        }
    }

    let esp: Option<char> = if opt.uefi {
        let l = match opt.esp {
            Some(c) => c,
            None => crate::mount_esp('S')?,
        };
        log.push(format!("ESP 盘符：{l}:"));
        Some(l)
    } else if let Some(c) = opt.esp {
        Some(c)
    } else {
        // BIOS + 没指定目标分区：`bcdboot` 只给 `/f BIOS` 会直接打印帮助并失败，必须给 `/s`。
        // 先找宿主盘上的系统分区（根上有 bootmgr 或 \Boot）；全新盘 / 只用 PE 光盘启动的虚拟机
        // 找不到，就把引导写进 **VHD 自己** —— Hyper-V 直接把这个 vhdx 当硬盘启动时，
        // bootmgr 与 \Boot\BCD 本来就长在 VHD 里。
        let parts = crate::boot_partitions();
        match parts
            .iter()
            .find(|p| p.has_bootmgr)
            .or_else(|| parts.first())
        {
            Some(p) => {
                log.push(format!(
                    "[引导] 自动选择系统分区 {}:（{}）",
                    p.letter,
                    p.label()
                ));
                Some(p.letter)
            }
            None => {
                log.push(format!(
                    "[引导] 宿主盘上没有系统分区（无 bootmgr / \\Boot），把引导写进 VHD 自己（{w}:）——\
                     直接挂这个 VHD 启动就是这个形态"
                ));
                Some(w)
            }
        }
    };
    repair_boot(w, esp, opt.uefi, log)?;

    // ---- Win7 宿主引导兼容（0.6.35）----
    // bcdboot 顺带把 bootmgr、\Boot\BCD、boot.sdi、Fonts、语言 mui 换成了 VHD 里那份；
    // 但 bootvhd.dll 它不拷 —— 而 GHOST 精简版 Win7 的 System32 里本来就没有它，
    // bootmgr 解析 vhd= 时无解析器可用，整条条目被**静默跳过**（菜单里什么都不显示）。
    // 这里做一次“校验 + 补差”，源文件全部取自本 VHDX，替换前先备份到
    // <活动分区>:\VHD1K_BootBackup_<时间戳>\，可一键回滚。
    if opt.win7_compat {
        if let Some(t) = esp {
            match crate::legacy::ensure(t, w, log) {
                Ok(rep) => {
                    if rep.legacy && !rep.ok {
                        log.push(
                            "[警告] Win7 宿主引导链有组件没补齐，重启后菜单里可能仍看不到这个系统"
                                .to_string(),
                        );
                    }
                }
                Err(e) => log.push(format!(
                    "[警告] Win7 宿主引导兼容未完成：{e}\n\
                     安装本身不受影响；如重启后菜单里没有这个系统，\
                     请先确认活动分区上 Boot\\bootvhd.dll 是否存在。"
                )),
            }
        }
    }
    Ok(esp)
}

/// 第五阶段：把 bcdboot 建的那条改成指向 VHD、清掉临时条目、同一 VHD 去重、
/// 菜单名/倒计时/首次启动脚本，最后返回菜单描述。
fn point_and_menu(
    opt: &InstallOptions,
    w: char,
    esp: Option<char>,
    sys_name: &str,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<String> {
    progress("[5/5] 把启动项指向 VHD".to_string());
    // 存储选择：
    //  · UEFI：能用 ESP 上那份 BCD 就用它，打不开就退回当前存储；
    //  · BIOS：没有 ESP 可用，正常系统里直接写当前存储即可；但在 PE 里“当前存储”是
    //    PE 自己那份（X: 上的临时 BCD），写进去重启就没了 —— 现场表现就是装完能启动到
    //    PE、菜单里却永远没有这个 VHD 系统。这时必须改用 detect_store() 找到的离线
    //    \Boot\BCD（0.6.15 修）。
    let store: Option<PathBuf> = if opt.uefi {
        match esp.and_then(esp_bcd_store) {
            Some(p) => match dump_all(Some(&p)) {
                Ok(_) => Some(p),
                Err(e) => {
                    log.push(format!(
                        "[提示] 打不开 {}（{e}），改用当前系统存储",
                        p.display()
                    ));
                    None
                }
            },
            None => None,
        }
    } else {
        // BIOS：刚在目标分区重建过 BCD，优先直接读写那份文件。
        // 不能只看 live_available()：PE 里 bcdedit 不带 /store 有时也能打开（它指的是
        // 活动分区上那份），但 `{current}` 这类别名并不存在，后面复制条目就会报
        // “指定的项标识符无效”。优先用显式 /store，打不开（运行中的 Windows 会拒绝
        // 访问自己的 BCD）再退回实时存储。
        let mut chosen: Option<PathBuf> = None;
        if let Some(t) = esp {
            let p = PathBuf::from(format!("{t}:\\Boot\\BCD"));
            if p.is_file() {
                match dump_all(Some(&p)) {
                    Ok(_) => {
                        log.push(format!(
                            "[存储] 使用刚重建的离线 BCD：{}",
                            p.display()
                        ));
                        chosen = Some(p);
                    }
                    Err(e) => log.push(format!(
                        "[提示] {} 打不开（{e}），改用当前系统存储",
                        p.display()
                    )),
                }
            }
        }
        match chosen {
            Some(p) => Some(p),
            None => {
                if crate::live_available() {
                    log.push("[存储] 写入当前系统存储（正在运行的系统）".to_string());
                    None
                } else {
                    let cands = crate::store_candidates();
                    match cands.first() {
                        Some(c) => {
                            log.push(format!(
                                "[存储] 当前环境没有实时存储（PE），改用离线 BCD：{}",
                                c.label()
                            ));
                            if c.suspicious() {
                                log.push(format!(
                                    "[警告] 这份 BCD 在{}上，很可能不是固件实际启动的那份；\
                                     装完菜单里看不到这个系统时，改用另一份重写一次：{}",
                                    if c.removable { "可移动介质" } else { "非系统盘" },
                                    cands
                                        .iter()
                                        .map(|x| x.label())
                                        .collect::<Vec<_>>()
                                        .join("；")
                                ));
                            }
                            let p = c.path.clone();
                            match dump_all(Some(&p)) {
                                Ok(_) => Some(p),
                                Err(e) => {
                                    log.push(format!(
                                        "[警告] 离线 BCD {} 打不开（{e}），只能写当前存储，PE 里重启后会丢",
                                        p.display()
                                    ));
                                    None
                                }
                            }
                        }
                        None => {
                            log.push(
                                "[警告] 没找到离线 \\Boot\\BCD（BIOS 的“系统保留”分区可能没有盘符），\
                                 启动项会写进当前存储，PE 里重启后会丢；请先给那个分区分配盘符再安装"
                                    .to_string(),
                            );
                            None
                        }
                    }
                }
            }
        }
    };
    let desc = crate::vhd_menu_name(sys_name, &opt.vhd);
    let vhd = opt.vhd.clone();
    let want_key = crate::device_vhd_key(&format!(
        "vhd={}",
        crate::vhd_location(&vhd).unwrap_or_default()
    ))
    .unwrap_or_default();

    // bcdboot 建出来的那条有两种写法：老环境写 partition=W:（卸载 VHD 后就失效），
    // 新一点的 bcdboot 知道源在 VHD 里，直接写 vhd=...。两种都得认出来并补齐 path
    // 与 detecthal —— 只认 partition=W: 会漏掉后者：于是“新建一条”再“去重删掉新建的、
    // 留下 bcdboot 那条”，最终条目少了 detecthal（2026-12-18 虚拟机实测：VHD 标记和
    // winload.exe 都对，唯独检测 HAL 是关的）。
    let mut fixed = false;
    if let Ok(entries) = dump_all(store.as_deref()) {
        for e in &entries {
            if !is_install_entry(e, w, &want_key) {
                continue;
            }
            match point_to_vhd(&e.id, &vhd, Some(opt.uefi), store.as_deref()) {
                Ok(()) => {
                    let _ = set_description(&e.id, &desc, store.as_deref());
                    log.push(format!("已把启动项 {} 指向 {}", e.id, vhd.display()));
                    fixed = true;
                }
                Err(err) => log.push(format!("[警告] 改写 {} 失败：{err}", e.id)),
            }
        }
    }

    if !fixed {
        // 没有可改写的条目（或存储打不开）：直接新建一条 VHD 启动项
        let id = add_vhd_entry(&vhd, &desc, Some(opt.uefi), store.as_deref()).or_else(|e| {
            log.push(format!("[提示] 指定存储失败（{e}），改用当前系统存储再试一次"));
            add_vhd_entry(&vhd, &desc, Some(opt.uefi), None)
        })?;
        log.push(format!("已新建启动项 {id} -> {}", vhd.display()));
    }

    // bcdboot 留下的临时条目（仍指向 W: 的）清掉，避免菜单里多一条进不去的项
    if let Ok(entries) = dump_all(store.as_deref()) {
        let target_dev = format!("partition={w}:");
        for e in &entries {
            if e.device().eq_ignore_ascii_case(&target_dev) {
                let _ = delete(&e.id, store.as_deref());
                log.push(format!("已清理指向 {w}: 的临时启动项 {}", e.id));
            }
        }
    }

    // 同一个 VHD 的多条引导：bcdboot 每重建一次就会多留一条，上一次失败的安装也会剩一条，
    // 于是菜单里出现两条一模一样的系统（2026-12-17 现场：f9bcb1aa 与 fa0c20da 都指向
    // win10.vhdx）。这里只针对**本次装的这个 VHD** 去重，保留默认项（没有就留第一条）。
    if let Ok(entries) = dump_all(store.as_deref()) {
        let want = crate::device_vhd_key(&format!(
            "vhd={}",
            crate::vhd_location(&vhd).unwrap_or_default()
        ))
        .unwrap_or_default();
        let default_id = crate::boot_manager(&entries)
            .and_then(|m| m.guid_of("default"))
            .unwrap_or_default();
        let extra = crate::extra_same_vhd(&entries, &want, &default_id);
        for id in &extra {
            if delete(id, store.as_deref()).is_ok() {
                log.push(format!(
                    "[清理] 同一 VHD 有 {} 条引导，已删除多余的 {id}",
                    extra.len() + 1
                ));
            }
        }
        // 去重留下的是 bcdboot 建的那条（菜单名还是 bcdboot 的默认值「Windows 10」），
        // 这里把它的菜单名也统一成「系统名 VHD/VHDX [文件名]」，否则用户从菜单里
        // 看不出哪条是 VHD 系统。
        let keep = entries
            .iter()
            .find(|e| {
                crate::entry_vhd_key(e).as_deref() == Some(want.as_str())
                    && !extra.iter().any(|x| x.eq_ignore_ascii_case(&e.id))
            })
            .map(|e| (e.id.clone(), e.title()));
        if let Some((keep, title)) = keep {
            // 留下来的这条可能是 bcdboot 建的老条目（上一版只给它改了名，没补加载器），
            // 再走一遍 point_to_vhd 把 path / detecthal 补齐，免得菜单里出现
            // 「VHD 标记对、winload.exe 对、检测 HAL 却是关的」这种口径缺口。
            if let Err(e) = point_to_vhd(&keep, &vhd, Some(opt.uefi), store.as_deref()) {
                log.push(format!("[警告] 启动项 {keep} 的加载器没写成：{e}"));
            }
            if title != desc {
                match set_description(&keep, &desc, store.as_deref()) {
                    Ok(()) => {
                        log.push(format!("[菜单] 启动项 {keep} 的名称改为「{desc}」"));
                    }
                    Err(e) => log.push(format!("[警告] 启动项名称写入失败：{e}")),
                }
            }
        }
    }

    // 启动菜单倒计时统一成 6 秒：Windows 装完默认 30 秒，一直停在那儿很浪费时间，
    // 而 6 秒足够看清菜单项、也留了按键的时间。已经就是 6 的不动。
    //
    // 2026-12-17 现场补的关键一条：`displaybootmenu No` 的时候，Win10 的图形启动菜单
    // 不采用我们写的 `timeout`，重启后照样按默认 30 秒走（实测 BCD 里 6 秒被改回 30）。
    // 手工把 `displaybootmenu` 设成 Yes 之后 6 秒立刻生效。所以两个值必须一起写，
    // 写完再回读一次确认，日志里能直接看到结果。
    if let Ok(entries) = dump_all(store.as_deref()) {
        let bm = crate::boot_manager(&entries);
        let cur = bm.as_ref().map(|m| m.val("timeout")).unwrap_or_default();
        let cur = cur.trim().to_string();
        if cur != "6" {
            match crate::set_timeout(6, store.as_deref()) {
                Ok(()) => log.push(format!(
                    "[菜单] 启动菜单倒计时已设为 6 秒（原来是{}）",
                    if cur.is_empty() {
                        "未设置，默认 30 秒".to_string()
                    } else {
                        format!(" {cur} 秒")
                    }
                )),
                Err(e) => log.push(format!("[警告] 设置菜单倒计时失败：{e}")),
            }
        }
        let show = bm
            .as_ref()
            .map(|m| m.val("displaybootmenu"))
            .unwrap_or_default();
        if !show.trim().eq_ignore_ascii_case("yes") {
            match crate::set_display_menu(true, store.as_deref()) {
                Ok(()) => log.push(
                    "[菜单] 已打开启动菜单显示（displaybootmenu Yes，不打开时倒计时不生效）"
                        .to_string(),
                ),
                Err(e) => log.push(format!("[警告] 设置显示启动菜单失败：{e}")),
            }
        }
        if let Ok(after) = dump_all(store.as_deref()) {
            if let Some(m) = crate::boot_manager(&after) {
                let t = m.val("timeout").trim().to_string();
                let d = m.val("displaybootmenu").trim().to_string();
                if t == "6" && d.eq_ignore_ascii_case("yes") {
                    log.push("[菜单] 回读确认：倒计时 6 秒、显示启动菜单".to_string());
                } else {
                    log.push(format!(
                        "[警告] 菜单设置回读不一致：timeout={t}、displaybootmenu={d}"
                    ));
                }
            }
        }
    }

    log.push(
        "提示：首次进入系统会自动展开系统文件，VHD 会明显变大；这是正常现象。".to_string(),
    );
    // 必须放在菜单设置之后：这是给“第二次启动”准备的补写（见函数头上那段现场记录）。
    if let Err(e) = write_first_boot_menu(w, MENU_TIMEOUT, log) {
        log.push(format!(
            "[警告] 首次启动脚本没写成：{e}（进系统后倒计时可能又变 30 秒，\
             可用「启动管理 → 全局设置 → 保存全局」重设）"
        ));
    }
    Ok(desc)
}

/// 这条 BCD 项是不是“本次安装刚建的那条”，需要补写 vhd= / path / detecthal。
///
/// 两种来源都算：bcdboot 写的老形式 `partition=W:`（W 是本次挂载的 VHD 卷），
/// 以及 bcdboot 直接按 VHD 启动项写的 `vhd=...`（键与本 VHD 一致）。
fn is_install_entry(e: &crate::EntryDetail, w: char, want_key: &str) -> bool {
    let target_dev = format!("partition={w}:");
    if e.device().eq_ignore_ascii_case(&target_dev)
        || e.get("osdevice").unwrap_or("").eq_ignore_ascii_case(&target_dev)
    {
        return true;
    }
    !want_key.is_empty() && crate::entry_vhd_key(e).as_deref() == Some(want_key)
}

/// ESP 上的 BCD 路径（存在才算）。
fn esp_bcd_store(esp: char) -> Option<PathBuf> {
    let p = PathBuf::from(format!("{esp}:\\EFI\\Microsoft\\Boot\\BCD"));
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wim_info_en() {
        let text = "Deployment Image Servicing and Management tool\n\nDetails for image : X:\\sources\\install.wim\n\nIndex : 1\nName : Windows 11 Home\nDescription : Windows 11 Home\nSize : 15,000,000,000 bytes\n\nIndex : 3\nName : Windows 11 Pro\nDescription : Windows 11 Pro\n";
        let v = parse_wim_info(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].index, 3);
        assert_eq!(v[1].name, "Windows 11 Pro");
    }

    #[test]
    fn wim_info_zh() {
        let text = "索引: 1\n名称: Windows 10 家庭版\n描述: Windows 10 Home\n大小: 100 bytes\n\n索引: 2\n名称: Windows 10 专业版\n";
        let v = parse_wim_info(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "Windows 10 家庭版");
    }

    #[test]
    fn percent_parse() {
        assert_eq!(percent_of("[==========  45.0%  ]"), Some(45));
        assert_eq!(percent_of("[                    0.0%  ]"), Some(0));
        assert_eq!(percent_of("no percent here"), None);
    }

    #[test]
    fn find_image_fallback() {
        let root = std::env::temp_dir().join(format!("vhd1k-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 第三方合盘：根目录只有一个任意名字的 .esd，没有 sources\install.*
        std::fs::create_dir_all(root.join("sources")).unwrap();
        std::fs::write(root.join("sources").join("boot.wim"), b"x").unwrap();
        let esd = root.join("雨晨 Windows 11 IoT 企业版 26H1 极简增强版.esd");
        std::fs::write(&esd, b"x").unwrap();
        assert_eq!(find_image_file(&root), Some(esd));

        // 标准结构仍然优先 install.*，不会被同目录的 boot.wim 抢走
        let std_dir = root.join("std");
        std::fs::create_dir_all(std_dir.join("sources")).unwrap();
        std::fs::write(std_dir.join("sources").join("boot.wim"), b"x").unwrap();
        let inst = std_dir.join("sources").join("install.esd");
        std::fs::write(&inst, b"x").unwrap();
        assert_eq!(find_image_file(&std_dir), Some(inst));

        // 只有 boot.wim 时不认
        let boot_only = root.join("bootonly");
        std::fs::create_dir_all(boot_only.join("sources")).unwrap();
        std::fs::write(boot_only.join("sources").join("boot.wim"), b"x").unwrap();
        assert_eq!(find_image_file(&boot_only), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 2026-12-18 35.1 回归：ISO 挂上之后必须去挂载盘符找装镜像。
    /// 当时的 bug 是 source 为文件时仍拿 ISO 路径去 find_image_file（对文件返回 None），
    /// 于是「已挂载 ISO -> H:」紧接着「安装源里找不到装镜像」。
    #[test]
    fn search_root_prefers_mounted_letter() {
        let iso = PathBuf::from(r"D:\Windows 10 企业版 LTSC 2019\Win10_LTSC_2019_x64.iso");
        // 挂了 ISO：搜索根是挂载盘符的根，与 ISO 路径无关
        assert_eq!(search_root_for(&iso, Some('H')), PathBuf::from(r"H:\"));
        // 小写字母也归一成大写
        assert_eq!(search_root_for(&iso, Some('h')), PathBuf::from(r"H:\"));
        // 没挂载：目录/单个映像文件都用它自己
        let dir = PathBuf::from(r"D:\src\sources");
        assert_eq!(search_root_for(&dir, None), dir);
        let wim = PathBuf::from(r"D:\src\install.esd");
        assert_eq!(search_root_for(&wim, None), wim);

        // 挂载盘符的根能命中 sources\install.esd，ISO 文件路径则不可能命中
        let root = std::env::temp_dir().join(format!("vhd1k-iso-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sources")).unwrap();
        let esd = root.join("sources").join("install.esd");
        std::fs::write(&esd, b"x").unwrap();
        let mounted_root = search_root_for(&root, Some('Z'));
        assert_eq!(mounted_root, PathBuf::from(r"Z:\"));
        // 以挂载根为基准（用真实目录模拟 Z:\ 的内容）
        assert_eq!(find_image_file(&root), Some(root.join("sources").join("install.esd")));
        // ISO 文件本身永远不算装镜像
        let iso_file = root.join("fake.iso");
        std::fs::write(&iso_file, b"x").unwrap();
        assert_eq!(find_image_file(&iso_file), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 2026-12-18 虚拟机 35.1 复跑暴露：bcdboot 把条目直接写成 vhd=... 时，
    /// 只认 partition=W: 会判定“没有可改写条目”，于是新建一条再被去重删掉，
    /// 最终留下的 bcdboot 条目没有 detecthal（界面上「检测 HAL」是关的）。
    #[test]
    fn install_entry_recognizes_bcdboot_vhd_form() {
        let vhd_loc = r"vhd=[D:]\vhd\win11.vhdx,locate=custom:12000002";
        let want = crate::device_vhd_key(vhd_loc).unwrap();

        let mk = |id: &str, dev: &str, osdev: Option<&str>| crate::EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: id.to_string(),
            fields: {
                let mut f = vec![("device".to_string(), dev.to_string())];
                if let Some(o) = osdev {
                    f.push(("osdevice".to_string(), o.to_string()));
                }
                f
            },
        };

        // 老形式：bcdboot 写成挂载卷的 partition=W:
        assert!(is_install_entry(&mk("{a}", "partition=W:", None), 'W', &want));
        // osdevice 是 W: 也算
        assert!(is_install_entry(
            &mk("{a}", "partition=C:", Some("partition=W:")),
            'W',
            &want
        ));
        // 新形式：bcdboot 直接写 vhd=，键与本 VHD 一致（大小写/盘符不影响）
        assert!(is_install_entry(&mk("{b}", vhd_loc, None), 'W', &want));
        assert!(is_install_entry(
            &mk("{b}", "partition=C:", Some(&vhd_loc.replace("[D:]", "[d:]"))),
            'W',
            &want
        ));
        // 别的 VHD、别的分区都不算
        assert!(!is_install_entry(
            &mk("{c}", r"vhd=[E:]\vhd\other.vhdx,locate=custom:12000002", None),
            'W',
            &want
        ));
        assert!(!is_install_entry(&mk("{d}", "partition=C:", None), 'W', &want));
        // want_key 为空（拿不到 VHD 位置）时只按 W: 判，不能误伤
        assert!(!is_install_entry(&mk("{e}", vhd_loc, None), 'W', ""));
    }
}
#[cfg(test)]
mod first_boot_menu_tests {
    use super::*;

    #[test]
    fn 脚本里两个值都在() {
        let s = first_boot_menu_script(6);
        assert!(s.starts_with("@echo off\r\n"), "{s}");
        assert!(s.contains("bcdedit /set {bootmgr} displaybootmenu yes"), "{s}");
        assert!(s.contains("bcdedit /set {bootmgr} timeout 6"), "{s}");
        assert!(s.is_ascii(), "脚本必须纯 ASCII：{s}");
    }

    #[test]
    fn 阈值口径() {
        // 建多少 GB 的 VHDX，分区格式化后可用 MB 一大一小：按 MB 判、留 512 MB 容差，
        // 保证「刚好建 10 GB」能装、「9 GB / 8 GB」被拦。
        let min = MIN_FREE_MB;
        let rec = RECOMMEND_FREE_MB;
        assert!(10239u64 >= min, "10 GB 的盘要能过");
        assert!(9215u64 < min, "9 GB 的盘要拦");
        assert!(8183u64 < min, "8 GB 的盘要拦");
        assert!(12287u64 >= min && 12287u64 < rec, "12 GB 能过但要走警告");
        assert!(25599u64 >= rec, "建 25 GB 的盘不该再警告");
        assert!(24575u64 < rec, "建 24 GB 的盘仍要警告");
        assert_eq!(MENU_TIMEOUT, 6);
    }

    #[test]
    fn 没有旧脚本就整份写入() {
        let out = merge_first_boot(None, "@echo off\r\nX\r\n").unwrap();
        assert_eq!(out, b"@echo off\r\nX\r\n");
    }

    #[test]
    fn 已有本工具的段就跳过() {
        let old = b"@echo off\r\nrem ---- added by VHD(X) Tool 0.6.25 ----\r\n";
        assert!(merge_first_boot(Some(old), "@echo off\r\nX\r\n").is_none());
    }

    #[test]
    fn 别人的脚本末尾追加且先补换行() {
        let old = b"@echo off\r\nfoo.exe";
        let out = merge_first_boot(Some(old), "X\r\n").unwrap();
        assert_eq!(out, b"@echo off\r\nfoo.exe\r\nX\r\n");
    }
}
#[cfg(test)]
mod target_check_tests {
    use super::volume_too_small;

    fn gb(n: u64) -> u64 {
        n * 1024 * 1024 * 1024
    }

    #[test]
    fn 卷比_vhd_小就判定挂错盘() {
        assert!(volume_too_small(gb(10), gb(12)));
        assert!(volume_too_small(gb(8), gb(10)));
    }

    #[test]
    fn 分区开销不算挂错盘() {
        // 12 GB 的盘分区格式化后卷总容量会少几十 MB
        assert!(!volume_too_small(gb(12) - (64 << 20), gb(12)));
        assert!(!volume_too_small(gb(25), gb(25)));
        // 卷比 VHD 还大（差分链/截断过的元数据）不拦
        assert!(!volume_too_small(gb(12), gb(10)));
    }

    #[test]
    fn 读不到虚拟大小就不判() {
        assert!(!volume_too_small(0, 0));
        assert!(!volume_too_small(gb(10), 0));
    }
}
