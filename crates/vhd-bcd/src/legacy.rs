//! Win7（Windows 6.1）宿主引导链兼容。
//!
//! 背景（2026-12-17 ~ 12-18 老机现场）：在 Win7/MBR 机器上装 VHDX 系统，装完重启菜单里
//! **根本不出现**新系统那条。排查结论是两条：
//!
//!   1. Win7 的 `\bootmgr` 是 6.1 版，不认 `vhd=` 元素；
//!   2. GHOST 精简版 Win7 的 `Windows\System32` 里**没有 `bootvhd.dll`** ——
//!      bootmgr 解析 `vhd=[locate]...` 时找不到解析器，把整条条目**静默跳过**
//!      （不报错、不显示），这是最坑人的一种失败。
//!
//! 另外两个只影响观感、不影响能不能引导：
//!
//!   * `\Boot\zh-CN\bootmgr.exe.mui` 版本与 bootmgr 不匹配 → 整个菜单退回英文；
//!   * `\Boot\Fonts` 只有 Win7 那几个 2009 年的字体、缺 `chs_boot.ttf` / `msyh_boot.ttf`
//!     → 条目名变成 `Windows ????`。
//!
//! 本模块的做法：**组件全部取自刚装好的那个 VHDX 内部**（`\Windows\Boot\PCAT` 与
//! `\Windows\Boot\Fonts`），绝不从工具自身、PE 或网络取；每一项先比版本再决定是否覆盖，
//! 覆盖前先备份到 `<活动分区>:\VHD1K_BootBackup_<时间戳>\`，可一键回滚。
//!
//! 注意：`bcdboot`（[`crate::repair_boot`]）本身就会把 `bootmgr`、`\Boot\BCD`、
//! `boot.sdi`、`Fonts`、语言 mui 从源系统拷到目标分区，所以本模块多数时候只是
//! **校验 + 补差**；真正只有它会补的是 `bootvhd.dll`（bcdboot 不拷这个）。

use std::path::{Path, PathBuf};

use vhd_core::win;

use crate::{Error, Result};

/// 单个组件的处理结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// 版本已达标 / 文件已存在，无需改动
    Ready,
    /// 本次已替换或补齐
    Patched,
    /// 源里没有，跳过（可选组件）
    Skipped,
    /// 需要但没有写成功
    Failed,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Ready => "已就绪",
            State::Patched => "已补齐",
            State::Skipped => "跳过",
            State::Failed => "失败",
        }
    }
}

/// 一个组件的处理记录，用于日志与结果页。
#[derive(Clone, Debug)]
pub struct Item {
    /// 目标路径
    pub target: PathBuf,
    /// 源路径（`None` = 只检查不拷贝）
    pub source: Option<PathBuf>,
    pub state: State,
    /// 版本或失败原因
    pub note: String,
}

/// 一次兼容处理的完整结果。
#[derive(Clone, Debug)]
pub struct Report {
    /// 宿主 bootmgr 版本（读不到为空）
    pub host_version: String,
    /// 是否判定为 Win7（6.1）引导环境
    pub legacy: bool,
    /// 活动（引导）分区盘符
    pub boot_partition: char,
    /// 备份目录（有替换动作时才有）
    pub backup: Option<PathBuf>,
    pub items: Vec<Item>,
    /// 语言资源目录名，如 `zh-CN`
    pub lcid: String,
    /// 整体是否通过：没有任何 `Failed`
    pub ok: bool,
    /// 未执行的原因（非 Win7 / 非 PE / 引导就在 VHD 自己）
    pub skip_reason: Option<String>,
}

impl Report {
    fn skipped(boot: char, why: &str) -> Self {
        Self {
            host_version: String::new(),
            legacy: false,
            boot_partition: boot,
            backup: None,
            items: Vec::new(),
            lcid: String::new(),
            ok: true,
            skip_reason: Some(why.to_string()),
        }
    }

    /// 供日志/结果页直接拼的一段话。
    pub fn summary(&self) -> String {
        if let Some(why) = &self.skip_reason {
            return format!("未执行：{why}");
        }
        let patched = self.items.iter().filter(|i| i.state == State::Patched).count();
        let ready = self.items.iter().filter(|i| i.state == State::Ready).count();
        let failed: Vec<&Item> = self.items.iter().filter(|i| i.state == State::Failed).collect();
        let mut s = format!(
            "宿主引导 {} → 判定 Win7：{}；组件 {} 项（已补齐 {}、已就绪 {}、失败 {}）",
            if self.host_version.is_empty() {
                "版本未读到".to_string()
            } else {
                self.host_version.clone()
            },
            if self.legacy { "是" } else { "否" },
            self.items.len(),
            patched,
            ready,
            failed.len()
        );
        if let Some(b) = &self.backup {
            s.push_str(&format!("；备份 {}", b.display()));
        }
        if !failed.is_empty() {
            s.push_str(&format!(
                "；失败项：{}",
                failed
                    .iter()
                    .map(|i| i.target.display().to_string())
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        s
    }
}

/// 版本字符串 → (major, minor)。`6.1.7601.24545` → (6, 1)。
pub fn parse_major_minor(v: &str) -> Option<(u32, u32)> {
    let mut it = v.trim().split('.');
    let major = it.next()?.parse::<u32>().ok()?;
    let minor = it.next().unwrap_or("0").parse::<u32>().ok().unwrap_or(0);
    Some((major, minor))
}

/// 宿主 bootmgr 是否属于 Win7（6.1）这一代引导环境。
///
/// 判据与现场一致：活动分区根上的 `\bootmgr` 主版本 < 6.2。读不到版本时**不当作 Win7**，
/// 交给上层按“未知”处理（避免在正常的 Win10/11 宿主上误替换引导文件）。
pub fn is_legacy_version(v: &str) -> bool {
    matches!(parse_major_minor(v), Some((maj, _)) if maj < 6 || (maj == 6 && parse_major_minor(v).unwrap().1 < 2))
}

/// 读活动分区 `\bootmgr` 的版本。
pub fn host_boot_version(boot: char) -> Option<String> {
    win::file_version(&PathBuf::from(format!("{boot}:\\bootmgr")))
}

/// 一对路径：`(宿主分区上的 \bootmgr, VHD 系统里的 PCAT\bootmgr.exe)`。
///
/// 这两个文件在 `bcdboot /s <分区>` 之后应当**逐字节相同**——bcdboot 干的就是把它们拷过去。
fn bootmgr_paths(boot: char, vhd: char) -> (PathBuf, PathBuf) {
    (
        PathBuf::from(format!("{boot}:\\bootmgr")),
        PathBuf::from(format!("{vhd}:\\Windows\\Boot\\PCAT\\bootmgr.exe")),
    )
}

/// 两个文件是否逐字节相同（大小不同、任一侧读不到都算不同）。
///
/// 不用哈希：这里只比一对几百 KB 的引导文件，直接读全量最省事，也不引入额外实现。
fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() || ma.len() == 0 {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// 读某盘上 `\Windows` 的版本（用来判断“这台 VHD 里装的是哪一代 Windows”）。
pub fn windows_version(letter: char) -> Option<String> {
    win::file_version(&PathBuf::from(format!(
        "{letter}:\\Windows\\System32\\ntoskrnl.exe"
    )))
}

/// 选 VHD 系统里 `\Windows\Boot\PCAT` 下的语言目录名。
///
/// 优先 `zh-CN`（本工具 bcdboot 固定 `/l zh-cn`），没有就退 `en-US`，再没有就用第一个。
pub fn pick_lcid(vhd: char) -> String {
    let base = PathBuf::from(format!("{vhd}:\\Windows\\Boot\\PCAT"));
    for want in ["zh-CN", "en-US"] {
        if base.join(want).join("bootmgr.exe.mui").is_file() {
            return want.to_string();
        }
    }
    if let Ok(rd) = std::fs::read_dir(&base) {
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir() && e.path().join("bootmgr.exe.mui").is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        if let Some(n) = names.into_iter().next() {
            return n;
        }
    }
    "zh-CN".to_string()
}

/// 校验 VHD 系统里是否具备可用的源文件。
///
/// `PCAT` 整个目录不存在 = 这个 VHDX 是按 **UEFI 布局**装的（只有 `EFI\`），
/// 这种机器要的是 `\EFI\Microsoft\Boot`，本模块直接拒绝，不做半套写入。
pub fn check_sources(vhd: char, lcid: &str) -> std::result::Result<(), String> {
    let boot = PathBuf::from(format!("{vhd}:\\Windows\\Boot"));
    let pcat = boot.join("PCAT");
    if !pcat.is_dir() {
        return Err(format!(
            "{} 不存在：这个 VHDX 是 UEFI 布局（只有 \\Windows\\Boot\\EFI），\
             本机是 BIOS 老机引导，无法从这里取 BIOS 版引导文件。\
             请用 Legacy/BIOS 模式重装这个 VHDX，或改在 UEFI 机器上安装。",
            pcat.display()
        ));
    }
    let must = [
        pcat.join("bootmgr"),
        pcat.join("bootvhd.dll"),
        pcat.join("boot.sdi"),
        pcat.join(lcid).join("bootmgr.exe.mui"),
    ];
    let missing: Vec<String> = must
        .iter()
        .filter(|p| !p.is_file())
        .map(|p| p.display().to_string())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "VHDX 里的引导源文件不全，缺少：{}。\n\
             这些文件应由系统映像自带，缺了说明映像被裁剪过，请换一个完整的安装源。",
            missing.join("、")
        ));
    }
    Ok(())
}

fn stamp() -> String {
    // 与仓库其它地方保持一致：本地时间 yyyymmdd-HHmm，由 `GetLocalTime` 取（不依赖 chrono）。
    win::local_stamp()
}

fn bak_name(rel: &Path) -> PathBuf {
    // bootmgr → bootmgr.bak；Boot\bootvhd.dll → Boot\bootvhd.dll.bak
    let mut s = rel.as_os_str().to_os_string();
    s.push(".bak");
    PathBuf::from(s)
}

fn ensure_parent(p: &Path) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        if !d.exists() {
            std::fs::create_dir_all(d)?;
        }
    }
    Ok(())
}

/// 把 `src` 覆盖到 `dst`，原文件先镜像到备份目录。
fn copy_with_backup(
    src: &Path,
    dst: &Path,
    boot: char,
    backup_root: Option<&Path>,
) -> std::result::Result<Option<PathBuf>, String> {
    ensure_parent(dst).map_err(|e| format!("建目录失败 {}：{e}", dst.display()))?;
    let mut made = None;
    if dst.is_file() {
        if let Some(root) = backup_root {
            let rel = dst
                .strip_prefix(PathBuf::from(format!("{boot}:\\")))
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|_| PathBuf::from(dst.file_name().unwrap_or_default()));
            let to = root.join(bak_name(&rel));
            ensure_parent(&to).map_err(|e| format!("建备份目录失败：{e}"))?;
            if !to.exists() {
                std::fs::copy(dst, &to)
                    .map_err(|e| format!("备份 {} 失败：{e}", dst.display()))?;
                made = Some(to);
            }
        }
    }
    std::fs::copy(src, dst).map_err(|e| format!("写 {} 失败：{e}", dst.display()))?;
    Ok(made)
}

/// 目标已存在且版本不低于源时，视为“已就绪”。
fn version_ok(dst: &Path, src: &Path) -> bool {
    if !dst.is_file() {
        return false;
    }
    match (win::file_version(dst), win::file_version(src)) {
        (Some(d), Some(s)) => match (parse_major_minor(&d), parse_major_minor(&s)) {
            (Some(a), Some(b)) => a >= b,
            _ => false,
        },
        // 读不到版本（比如 .ttf）时按存在即就绪
        (_, None) => true,
        _ => false,
    }
}

/// 执行 Win7 宿主兼容。
///
/// * `boot`：活动分区（`\bootmgr` 所在分区）
/// * `vhd`：刚装好的 VHDX 当前挂载的盘符
/// * `log`：追加日志
///
/// 只在 PE 里、且宿主确为 Win7 引导环境时动手；其余情况返回 `skip_reason`。
/// 任何一步失败都不会中断安装（返回的 `Report.ok=false`，由调用方记告警）。
pub fn ensure(boot: char, vhd: char, log: &mut Vec<String>) -> Result<Report> {
    let boot = boot.to_ascii_uppercase();
    let vhd = vhd.to_ascii_uppercase();

    if !win::is_pe() {
        log.push("[Win7兼容] 不在 WinPE 环境，跳过（该功能只在 PE 安装流程里可用）".to_string());
        return Ok(Report::skipped(boot, "非 WinPE 环境"));
    }
    if boot == vhd {
        log.push(format!(
            "[Win7兼容] 引导写在 VHD 自己（{boot}:）上，没有“宿主 Win7 引导链”需要升级，跳过"
        ));
        return Ok(Report::skipped(boot, "引导就在 VHD 自己"));
    }

    // 0.6.52：先比对文件，再看版本号。
    //
    // `bcdboot /s <分区>` 会直接把 `\Windows\Boot\PCAT\bootmgr.exe` 拷成 `<分区>:\bootmgr`，
    // 拷完这一步，宿主上就没有“Win7 6.1 引导链”了，兼容处理无从谈起。
    // 2026-12-22 现场（Win7 第一代虚拟机装 Win10 到 VHDX）暴露的问题：bcdboot 刚换完文件，
    // 紧接着读 `C:\bootmgr` 的版本资源却返回空，旧逻辑按“未知”跳过并写“不改动任何引导文件”，
    // 读起来像“一切正常”，实际是判据失效——真正需要补齐的场合也会被同样一句话掩盖。
    let (host_bm, src_bm) = bootmgr_paths(boot, vhd);
    if same_file(&host_bm, &src_bm) {
        log.push(format!(
            "[Win7兼容] {boot}:\\bootmgr 与 {vhd}:\\Windows\\Boot\\PCAT\\bootmgr.exe 完全一致\
             （bcdboot 刚换过），宿主引导链已是新系统那一代，无需再补齐"
        ));
        return Ok(Report::skipped(boot, "引导文件已由 bcdboot 换成新版本"));
    }

    let host_version = host_boot_version(boot).unwrap_or_default();
    if host_version.is_empty() {
        log.push(format!(
            "[Win7兼容][警告] 读不到 {boot}:\\bootmgr 的版本，且它与 {vhd}:\\Windows\\Boot\\PCAT\\
             \\bootmgr.exe 不是同一份 —— 宿主引导链可能仍是 Win7 的 6.1，\
             那样菜单里会看不到这个 VHD 系统。本次不改动任何引导文件，请重启前核对：\
             {boot}:\\bootmgr 的版本是否为 6.1（是就需手工用 {vhd}: 里的那份替换）"
        ));
        return Ok(Report::skipped(
            boot,
            "读不到宿主 bootmgr 版本，且引导文件与新系统不一致",
        ));
    }
    if !is_legacy_version(&host_version) {
        log.push(format!(
            "[Win7兼容] 宿主引导为 bootmgr {host_version}（≥6.2），不需要兼容处理"
        ));
        return Ok(Report::skipped(boot, "宿主不是 Win7 引导环境"));
    }

    let lcid = pick_lcid(vhd);
    check_sources(vhd, &lcid).map_err(Error::Failed)?;

    let src_pcat = PathBuf::from(format!("{vhd}:\\Windows\\Boot\\PCAT"));
    let src_fonts = PathBuf::from(format!("{vhd}:\\Windows\\Boot\\Fonts"));
    let dst_root = PathBuf::from(format!("{boot}:\\"));
    let dst_boot = dst_root.join("Boot");

    let backup_dir = dst_root.join(format!("VHD1K_BootBackup_{}", stamp()));
    log.push(format!(
        "[Win7兼容] 宿主 bootmgr {host_version}（Win7 引导环境）→ 开始从 {vhd}: 的 {lcid} 组件补齐引导链"
    ));
    log.push(format!(
        "[Win7兼容] 备份目录：{}（BCD 另存为 BCD.bak-<时间戳>）",
        backup_dir.display()
    ));
    // BCD 先导一份：后面不管成不成，都能 import 回来
    let bcd = dst_boot.join("BCD");
    if bcd.is_file() {
        if let Err(e) = std::fs::create_dir_all(&backup_dir) {
            log.push(format!("[Win7兼容][警告] 建备份目录失败：{e}"));
        }
        match crate::backup(&backup_dir, Some(&bcd)) {
            Ok(p) => log.push(format!("[Win7兼容] BCD 已导出：{}", p.display())),
            Err(e) => log.push(format!("[Win7兼容][警告] BCD 导出失败：{e}")),
        }
    }
    let backup_root = if backup_dir.is_dir() {
        Some(backup_dir.as_path())
    } else {
        None
    };

    let mut items: Vec<Item> = Vec::new();
    let push = |items: &mut Vec<Item>, target: PathBuf, source: Option<PathBuf>| {
        items.push(Item {
            target,
            source,
            state: State::Ready,
            note: String::new(),
        });
        items.len() - 1
    };

    // 1) bootmgr：Win7 的 6.1 版不认 vhd=，必须换
    let i = push(&mut items, dst_root.join("bootmgr"), Some(src_pcat.join("bootmgr")));
    // 2) \Boot\bootvhd.dll：bcdboot 不拷，缺了条目会被静默跳过
    let i_vhd_boot = push(
        &mut items,
        dst_boot.join("bootvhd.dll"),
        Some(src_pcat.join("bootvhd.dll")),
    );
    // 3) System32\bootvhd.dll：GHOST 精简版常见缺失，只在“缺”时补
    let i_vhd_sys = push(
        &mut items,
        dst_root.join("Windows\\System32\\bootvhd.dll"),
        Some(src_pcat.join("bootvhd.dll")),
    );
    // 4) 语言资源：决定菜单语言
    let i_mui = push(
        &mut items,
        dst_boot.join(format!("{lcid}\\bootmgr.exe.mui")),
        Some(src_pcat.join(format!("{lcid}\\bootmgr.exe.mui"))),
    );
    // 5) 字体：决定中文会不会变问号
    let i_fonts = push(&mut items, dst_boot.join("Fonts"), Some(src_fonts.clone()));
    // 6) boot.sdi / memtest.exe：图形菜单与内存诊断要用
    let i_sdi = push(&mut items, dst_boot.join("boot.sdi"), Some(src_pcat.join("boot.sdi")));
    let i_mem = push(
        &mut items,
        dst_boot.join("memtest.exe"),
        Some(src_pcat.join("memtest.exe")),
    );

    for idx in [i, i_vhd_boot, i_vhd_sys, i_mui, i_sdi] {
        let (dst, src) = (items[idx].target.clone(), items[idx].source.clone().unwrap());
        if !src.is_file() {
            items[idx].state = State::Failed;
            items[idx].note = "源文件不存在".to_string();
            continue;
        }
        // System32 那份只在缺失时补，存在就不动（不必要地改写系统盘文件）
        if idx == i_vhd_sys && dst.is_file() {
            items[idx].state = State::Ready;
            items[idx].note = "已存在，保持原样".to_string();
            continue;
        }
        if version_ok(&dst, &src) {
            items[idx].state = State::Ready;
            items[idx].note = win::file_version(&dst).unwrap_or_default();
            continue;
        }
        let before = win::file_version(&dst).unwrap_or_default();
        match copy_with_backup(&src, &dst, boot, backup_root) {
            Ok(_) => {
                items[idx].state = State::Patched;
                let after = win::file_version(&dst).unwrap_or_default();
                items[idx].note = if before.is_empty() {
                    format!("原缺失 → {}", if after.is_empty() { "已写入".into() } else { after })
                } else {
                    format!("{before} → {after}")
                };
            }
            Err(e) => {
                items[idx].state = State::Failed;
                items[idx].note = e;
            }
        }
    }

    // 字体是整目录：缺哪个补哪个（只补不删），最后再确认中文那套在
    if src_fonts.is_dir() {
        let mut added = 0usize;
        if let Ok(rd) = std::fs::read_dir(&src_fonts) {
            for e in rd.filter_map(|e| e.ok()) {
                let from = e.path();
                if !from.is_file() {
                    continue;
                }
                let Some(name) = from.file_name() else { continue };
                let to = items[i_fonts].target.join(name);
                if to.is_file() {
                    continue;
                }
                if let Err(err) = copy_with_backup(&from, &to, boot, None) {
                    items[i_fonts].state = State::Failed;
                    items[i_fonts].note = err;
                    break;
                }
                added += 1;
            }
        }
        if items[i_fonts].state != State::Failed {
            let chs = items[i_fonts].target.join("chs_boot.ttf");
            let msyh = items[i_fonts].target.join("msyh_boot.ttf");
            if !chs.is_file() {
                items[i_fonts].state = State::Failed;
                items[i_fonts].note = "补齐后仍缺 chs_boot.ttf（中文会显示成问号）".to_string();
            } else {
                items[i_fonts].state = if added > 0 {
                    State::Patched
                } else {
                    State::Ready
                };
                items[i_fonts].note = format!(
                    "本次补 {} 个文件；chs={}，msyh={}",
                    added,
                    if chs.is_file() { "有" } else { "缺" },
                    if msyh.is_file() { "有" } else { "缺（字体可能偏旧，不影响中文显示）" }
                );
            }
        }
    } else {
        items[i_fonts].state = State::Failed;
        items[i_fonts].note = "VHDX 里没有 \\Windows\\Boot\\Fonts".to_string();
    }

    // memtest 属于可选：源里没有就跳过
    if !items[i_mem]
        .source
        .as_ref()
        .map(|p| p.is_file())
        .unwrap_or(false)
    {
        items[i_mem].state = State::Skipped;
        items[i_mem].note = "源里没有 memtest.exe".to_string();
    } else if !items[i_mem].target.is_file() {
        let (src, dst) = (
            items[i_mem].source.clone().unwrap(),
            items[i_mem].target.clone(),
        );
        match copy_with_backup(&src, &dst, boot, None) {
            Ok(_) => {
                items[i_mem].state = State::Patched;
                items[i_mem].note = "已补齐".to_string();
            }
            Err(e) => {
                items[i_mem].state = State::Failed;
                items[i_mem].note = e;
            }
        }
    } else {
        items[i_mem].state = State::Ready;
    }

    for it in &items {
        log.push(format!(
            "[Win7兼容] {} {} —— {}",
            it.state.label(),
            it.target.display(),
            it.note
        ));
    }

    let ok = items.iter().all(|i| i.state != State::Failed);
    let report = Report {
        host_version,
        legacy: true,
        boot_partition: boot,
        backup: backup_root.map(|p| p.to_path_buf()),
        items,
        lcid,
        ok,
        skip_reason: None,
    };
    log.push(format!("[Win7兼容] {}", report.summary()));
    if !ok {
        log.push(
            "[Win7兼容][警告] 有组件没补上：重启后菜单里可能仍看不到 VHD 系统，\
             或中文显示成问号。可按上面列出的备份目录回滚，或在 PE 里手工补齐后再试。"
                .to_string(),
        );
    }
    Ok(report)
}

/// 回滚：把备份目录里的 `*.bak` 按原相对路径写回活动分区。
pub fn rollback(boot: char, backup: &Path, log: &mut Vec<String>) -> Result<()> {
    crate::ensure_admin()?;
    if !backup.is_dir() {
        return Err(Error::Failed(format!("备份目录不存在：{}", backup.display())));
    }
    let root = PathBuf::from(format!("{}\\", boot.to_ascii_uppercase()));
    let mut n = 0usize;
    let mut walk = vec![backup.to_path_buf()];
    while let Some(dir) = walk.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                walk.push(p);
                continue;
            }
            let Some(name) = p.file_name().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            let Some(orig) = name.strip_suffix(".bak") else {
                continue; // BCD.bak-xxx 之类不在这里回滚，走 bcd restore
            };
            let rel = p
                .strip_prefix(backup)
                .ok()
                .and_then(|r| r.parent().map(|d| d.join(orig)))
                .unwrap_or_else(|| PathBuf::from(orig));
            let dst = root.join(&rel);
            ensure_parent(&dst).map_err(|e| Error::Failed(format!("建目录失败：{e}")))?;
            std::fs::copy(&p, &dst)
                .map_err(|e| Error::Failed(format!("还原 {} 失败：{e}", dst.display())))?;
            log.push(format!("[回滚] {} ← {}", dst.display(), p.display()));
            n += 1;
        }
    }
    log.push(format!("[回滚] 共还原 {n} 个文件，重启后应恢复原引导链"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse() {
        assert_eq!(parse_major_minor("6.1.7601.24545"), Some((6, 1)));
        assert_eq!(parse_major_minor("10.0.17763.1"), Some((10, 0)));
        assert_eq!(parse_major_minor(""), None);
        assert_eq!(parse_major_minor("abc"), None);
    }

    #[test]
    fn legacy_judgement() {
        assert!(is_legacy_version("6.1.7601.24545"));
        assert!(is_legacy_version("6.0.6002.1"));
        assert!(!is_legacy_version("6.2.9200.1"));
        assert!(!is_legacy_version("6.3.9600.1"));
        assert!(!is_legacy_version("10.0.17763.1"));
        assert!(!is_legacy_version(""));
    }

    /// 0.6.52：bcdboot 刚把 PCAT\bootmgr.exe 拷成宿主根上的 bootmgr 时，
    /// 这两个文件必须被判成“同一份”（此时兼容处理没有意义）。
    #[test]
    fn 引导文件逐字节相同才算已升级() {
        let dir = std::env::temp_dir().join(format!(
            "vhd1k_same_file_{}_{}",
            std::process::id(),
            stamp()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("bootmgr");
        let b = dir.join("bootmgr.exe");
        std::fs::write(&a, b"MZfake-bootmgr-10.0").unwrap();
        std::fs::write(&b, b"MZfake-bootmgr-10.0").unwrap();
        assert!(same_file(&a, &b), "内容相同应判同一份");

        // 少一个字节 → 不是同一份
        std::fs::write(&b, b"MZfake-bootmgr-10.").unwrap();
        assert!(!same_file(&a, &b), "大小不同不算同一份");

        // 大小相同、内容不同 → 不是同一份（版本不同但字节数撞上的情形）
        std::fs::write(&b, b"MZfake-bootmgr-6.10").unwrap();
        assert!(!same_file(&a, &b), "内容不同不算同一份");

        // 空文件 / 文件不存在 → 一律不算
        std::fs::write(&a, b"").unwrap();
        std::fs::write(&b, b"").unwrap();
        assert!(!same_file(&a, &b), "空文件不算同一份");
        assert!(!same_file(&a, &dir.join("not-exist")), "读不到不算同一份");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bak_naming() {
        assert_eq!(
            bak_name(Path::new("bootmgr")),
            PathBuf::from("bootmgr.bak")
        );
        assert_eq!(
            bak_name(Path::new("Boot\\bootvhd.dll")),
            PathBuf::from("Boot\\bootvhd.dll.bak")
        );
    }
}
