//! BCD（启动配置数据）操作。
//!
//! 原则：
//!   1. 任何写操作之前先 `/export` 一份备份，路径随日志返回，出问题可以 `/import` 还原；
//!   2. 只做“复制当前项 + 改 device/osdevice/path”这一条已知安全的路径；
//!   3. 中英文 bcdedit 输出都要能解析，不假设语言。

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use vhd_core::win;

pub mod install;
pub mod legacy;
pub use install::{install, volume_too_small, InstallOptions, SourceImage, MIN_FREE_MB, RECOMMEND_FREE_MB};
pub use legacy::{ensure as ensure_legacy_host, Report as LegacyReport, State as LegacyState};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug)]
pub enum Error {
    NotAdmin,
    Run(String),
    Failed(String),
    Parse(String),
    /// 其它外部命令（bcdboot / bootsect / bcdedit 之外的工具）失败，不套 bcdedit 的话术
    Tool(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotAdmin => write!(f, "需要管理员权限"),
            Error::Run(m) => write!(f, "{m}"),
            Error::Failed(m) => write!(f, "{m}"),
            Error::Parse(m) => write!(f, "输出无法解析：{m}"),
            Error::Tool(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// 执行 bcdedit。`store` 为空时操作“当前系统”存储（正常 Windows 里可用），
/// 在 WinPE 里必须指定 `/store`，否则会报“无法打开启动配置数据存储”。
/// 跑一个外部命令并把输出（含 stderr）一起交回来，失败时带输出报错。
fn run_exe(program: &str, args: &[&str]) -> Result<String> {
    let out = win::run_capture(program, args, None)
        .map_err(|e| Error::Run(e.to_string()))?;
    let mut text = win::oem_to_string(&out.stdout);
    let err = win::oem_to_string(&out.stderr);
    if !err.trim().is_empty() {
        text.push('\n');
        text.push_str(&err);
    }
    if !out.status.success() {
        // 带上“谁失败”，别让上层只看到一坨输出（0.6.25：以前 Display 统一加
        // 「bcdedit 返回失败」，结果磁盘空间不够、文件已存在这类错误也被套上这句）
        return Err(Error::Failed(format!("命令 {program} 返回失败：\n{text}")));
    }
    Ok(text)
}

fn bcdedit(args: &[&str], store: Option<&Path>) -> Result<String> {
    let store_text = store.map(|p| p.to_string_lossy().to_string());
    let mut full: Vec<&str> = args.to_vec();
    if let Some(s) = &store_text {
        full.push("/store");
        full.push(s.as_str());
    }
    let out = win::run_capture("bcdedit.exe", &full, None)
        .map_err(|e| Error::Run(e.to_string()))?;

    let mut text = win::oem_to_string(&out.stdout);
    let err = win::oem_to_string(&out.stderr);
    if !err.trim().is_empty() {
        text.push('\n');
        text.push_str(&err);
    }
    if !out.status.success() {
        return Err(Error::Failed(format!("bcdedit 返回失败：\n{text}")));
    }
    Ok(text)
}

pub(crate) fn ensure_admin() -> Result<()> {
    if win::is_admin() {
        Ok(())
    } else {
        Err(Error::NotAdmin)
    }
}

/// 自动定位 BCD 存储：优先 UEFI（ESP 上的 `\EFI\Microsoft\Boot\BCD`），其次 BIOS（`\Boot\BCD`）。
/// WinPE 里没有“当前系统”的 BCD，必须靠它找到离线存储。
pub fn detect_store() -> Option<PathBuf> {
    detect_stores().into_iter().next()
}

/// 一份离线 BCD 候选存储，带上“可信不可信”的判据。
///
/// 2026-12-18 现场教训：旧电脑在 PE 里装 VHDX 系统，`detect_stores` 按盘符顺序
/// 把 **U 盘**上的 `H:\EFI\Microsoft\Boot\BCD` 排在第一位并默认选中，工具把启动项
/// 写进了 U 盘那份，第一次进 OOBE 就崩在 specialize：
/// `BCD: File is not system store. File: \Device\HarddiskVolume6\EFI\Microsoft\Boot\BCD`。
/// 盘符顺序跟固件启动顺序毫无关系，必须按「这块盘是不是本机系统盘」重新排。
#[derive(Clone, Debug)]
pub struct StoreCandidate {
    pub path: PathBuf,
    /// 所在卷是可移动介质（U 盘 / 移动硬盘）
    pub removable: bool,
    /// 所在卷里有 `\Windows\System32\winload.exe`，即本机系统卷自己带的那份 BCD
    pub system_volume: bool,
    /// 所在卷与宿主系统盘是否在同一块物理磁盘上（固件最可能启动的就是它）
    /// `None` = 判断不了（ESP 这类无盘符卷有时拿不到分区信息，别乱扣帽子）
    pub on_system_disk: Option<bool>,
}

impl StoreCandidate {
    /// 界面上给这份存储贴的标签，例如 `H:\EFI\Microsoft\Boot\BCD · 可移动介质`。
    pub fn label(&self) -> String {
        let mut tag: Vec<&str> = Vec::new();
        if self.system_volume {
            tag.push("系统卷");
        } else if self.on_system_disk == Some(true) {
            tag.push("系统盘所在磁盘");
        }
        if self.removable {
            tag.push("可移动介质");
        }
        if tag.is_empty() {
            self.path.display().to_string()
        } else {
            format!("{} · {}", self.path.display(), tag.join(" · "))
        }
    }

    /// 明摆着不可能是固件启动的那份：在 U 盘上，或者查实了跟系统盘不在同一块盘上。
    /// 判断不了的一律不算可疑——误报比不报更让人不敢下手。
    pub fn suspicious(&self) -> bool {
        self.removable || self.on_system_disk == Some(false)
    }
}

/// 宿主系统所在的物理磁盘号（找不到就是空表，比如纯 PE 光盘启动的虚拟机）。
fn system_disk_numbers() -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for c in existing_drives() {
        let root = format!("{c}:\\");
        if !Path::new(&format!("{root}Windows\\System32\\winload.exe")).is_file() {
            continue;
        }
        if let Some(info) = win::partition_info(&root) {
            if !out.contains(&info.disk_number) {
                out.push(info.disk_number);
            }
        }
    }
    out
}

/// 判定一份 BCD 文件所在卷的属性。`host_disks` 由 [`system_disk_numbers`] 一次算好传进来。
fn store_candidate(path: &Path, host_disks: &[u32]) -> StoreCandidate {
    let root = win::volume_root(path).unwrap_or_else(|| path.display().to_string());
    let has_letter = root.len() >= 2 && root.as_bytes()[1] == b':';
    let removable = has_letter && win::is_removable(&root);
    let system_volume = Path::new(&format!("{root}Windows\\System32\\winload.exe")).is_file();
    let disk = win::partition_info(&root).map(|p| p.disk_number);
    // 只有“宿主系统盘问得到”且“这份 BCD 的分区也问得到”时才能下结论，否则留 None
    let on_system_disk = match disk {
        Some(d) if !host_disks.is_empty() => Some(host_disks.contains(&d)),
        _ => None,
    };
    StoreCandidate {
        path: path.to_path_buf(),
        removable,
        system_volume,
        on_system_disk,
    }
}

/// 可信度排序键（越小越可信）：不是可移动介质 → 查实与系统盘同盘 → 就是系统卷自己那份。
fn store_rank(c: &StoreCandidate) -> (bool, bool, bool) {
    (c.removable, c.on_system_disk != Some(true), !c.system_volume)
}

/// 列出所有能找到的离线 BCD，**按可信度排序**（最像固件真正启动的那份在前）。
///
/// 排序依据（从高到低）：不是可移动介质 → 与系统盘同盘 → 就是系统卷自己那份。
pub fn store_candidates() -> Vec<StoreCandidate> {
    let mut esps: Vec<PathBuf> = Vec::new();
    let mut bioss: Vec<PathBuf> = Vec::new();
    for c in b'A'..=b'Z' {
        let letter = c as char;
        let efi = PathBuf::from(format!("{letter}:\\EFI\\Microsoft\\Boot\\BCD"));
        if efi.is_file() {
            esps.push(efi);
        }
        let b = PathBuf::from(format!("{letter}:\\Boot\\BCD"));
        if b.is_file() {
            bioss.push(b);
        }
    }

    // 第二轮：没有盘符的分区。BIOS 机器的“系统保留”分区（100~500MB，纯 NTFS）
    // 通常不挂盘符，只按 A:-Z: 找永远是 0 个，PE 里改完就白改。这里用卷 GUID 探。
    for vol in win::volumes() {
        if !vol.letters.is_empty() {
            continue; // 有盘符的上面已经看过
        }
        let root = vol.guid.as_str();
        let efi = PathBuf::from(format!("{root}EFI\\Microsoft\\Boot\\BCD"));
        if efi.is_file() {
            esps.push(efi);
        }
        let b = PathBuf::from(format!("{root}Boot\\BCD"));
        if b.is_file() {
            bioss.push(b);
        }
    }

    esps.extend(bioss);
    let host_disks = system_disk_numbers();
    let mut list: Vec<StoreCandidate> = esps
        .iter()
        .map(|p| store_candidate(p, &host_disks))
        .collect();
    // 稳定排序：同一档里保持“ESP 在前、BIOS 在后”的原有顺序
    list.sort_by_key(store_rank);
    list
}

/// 列出所有能找到的离线 BCD 存储（ESP 的在前，BIOS 的在后），已按可信度排序。
///
/// PE 里出现两份以上 BCD 时（两块盘各带一个 ESP、或者 ESP 之外还留着一份旧的
/// `\EFI\Microsoft\Boot\BCD`），仅凭盘符顺序挑第一个**不代表**固件真正启动的那份，
/// 会出现“界面里改得漂漂亮亮、重启毫无变化”。所以这里把候选全交出去由人确认。
pub fn detect_stores() -> Vec<PathBuf> {
    store_candidates().into_iter().map(|c| c.path).collect()
}

/// 0.6.56：VHD 宿主盘与已找到的 BCD 引导盘不在同一物理/虚拟磁盘时，给出软提示。
///
/// 2026-12-22 Hyper-V 一代虚拟机现场：VHDX 写在第二块 SCSI 数据盘里，系统内 bcdedit
/// 回读完全正常，但 Win7/bootmgr 早期阶段读不到该控制器上的磁盘，开机菜单直接不显示
/// 新项；关机把磁盘改挂 IDE 后恢复。客户机内部拿不到宿主机的控制器型号，不能把这条
/// 判成“SCSI 配置错误”，只能用“跨物理磁盘”做间接预警。
///
/// 盘号未知、没有找到 BCD 候选、或 VHD 与任一 BCD 同盘时都返回 `None`：宁可漏报，
/// 也不能在 VHD 原生启动（运行中的 `C:` 是 VHD 自身）这种正常布局下误报。
pub fn cross_disk_boot_hint(vhd: &Path, store: Option<&Path>) -> Option<String> {
    let root = win::volume_root(vhd)?;
    let info = win::partition_info(&root)?;
    if info.disk_number == u32::MAX {
        return None;
    }
    let boot_disks = bcd_store_disk_numbers(store);
    cross_disk_hint_text(info.disk_number, &boot_disks)
}

/// 取本次写入 BCD 所在卷的物理盘号；离线存储以用户选中的那份为准，实时系统则枚举
/// 所有能找到的 BCD（ESP/活动分区/无盘符卷），与任一份同盘都不报警。
fn bcd_store_disk_numbers(store: Option<&Path>) -> Vec<u32> {
    let mut out = Vec::new();
    let mut push_path = |p: &Path| {
        let Some(root) = win::volume_root(p) else {
            return;
        };
        let Some(info) = win::partition_info(&root) else {
            return;
        };
        if info.disk_number != u32::MAX && !out.contains(&info.disk_number) {
            out.push(info.disk_number);
        }
    };
    match store {
        Some(p) => push_path(p),
        None => {
            for c in store_candidates() {
                push_path(&c.path);
            }
        }
    }
    out
}

/// 纯函数：只有 VHD 盘号和至少一个 BCD 盘号都确定、且互不相同才生成提示。
fn cross_disk_hint_text(vhd_disk: u32, boot_disks: &[u32]) -> Option<String> {
    if vhd_disk == u32::MAX || boot_disks.is_empty() || boot_disks.contains(&vhd_disk) {
        return None;
    }
    let disks = boot_disks
        .iter()
        .map(|n| format!("磁盘{n}"))
        .collect::<Vec<_>>()
        .join("、");
    Some(format!(
        "[提示] 该 VHD 位于另一块物理/虚拟磁盘（磁盘{vhd_disk}），与已找到的引导 BCD \
         所在磁盘（{disks}）不同。若重启后启动菜单不显示该项，或选中后无法引导，请检查该磁盘的\
         控制器、客户机存储驱动以及 VHD 文件位置；Hyper-V 一代虚拟机可尝试把数据盘改挂到 IDE \
         控制器后再启动验证。"
    ))
}

/// BIOS 引导的候选目标分区（“系统分区 / 活动分区”）。
///
/// BIOS 机器上 `bcdboot` 要写的是**活动分区**（通常是那个 100~500MB 的系统保留分区，
/// 或系统盘本身），根上带 `bootmgr` 与 `\Boot` 目录。不指定它时 bcdboot 会写进
/// “当前运行的系统分区”——在 PE 里就是 PE 自己的启动介质，改动重启即失效。
#[derive(Clone, Debug)]
pub struct BootPart {
    pub letter: char,
    pub fs: String,
    pub has_bootmgr: bool,
    pub has_bcd: bool,
}

impl BootPart {
    pub fn label(&self) -> String {
        format!(
            "{}{}  · {}  · {}  · BCD {}",
            self.letter,
            ':',
            self.fs,
            if self.has_bootmgr { "bootmgr" } else { "无 bootmgr" },
            if self.has_bcd { "已存在" } else { "缺失" }
        )
    }
}

/// 列出可作为 BIOS 引导目标的卷（有盘符、根上有 `bootmgr` 或 `\Boot`）。
pub fn boot_partitions() -> Vec<BootPart> {
    let mut out = Vec::new();
    for c in existing_drives() {
        let root = format!("{c}:\\");
        let has_bootmgr = Path::new(&format!("{root}bootmgr")).is_file();
        let has_boot_dir = Path::new(&format!("{root}Boot")).is_dir();
        if !has_bootmgr && !has_boot_dir {
            continue;
        }
        out.push(BootPart {
            letter: c,
            fs: win::volume_info(&root)
                .map(|v| v.fs_name)
                .unwrap_or_else(|| "未知".into()),
            has_bootmgr,
            has_bcd: Path::new(&format!("{root}Boot\\BCD")).is_file(),
        });
    }
    out
}

/// 能不能用“当前系统”的实时存储（即 bcdedit 不带 `/store`）。
pub fn live_available() -> bool {
    bcdedit(&["/enum", "{bootmgr}"], None).is_ok()
}

/// 实时存储是不是真的能列出条目。
///
/// 2026-12-18 虚拟机 PE 现场：`bcdedit /enum {bootmgr}` 能过（探活成功），
/// 但真正要用的 `bcdedit /enum /v` 报「无法打开启动配置数据存储。系统找不到指定的文件。」
/// ——探活用的命令和实际用的命令不是一条，结论就不可信。这里用实际那条命令实测。
///
/// 非管理员时 `bcdedit` 本身就跑不起来，无法判断，按“可用”处理：
/// 宁可留在实时存储上去报错，也不能把写操作导到离线那份 BCD 上。
pub fn live_list_works() -> bool {
    // 普通权限下 bcdedit 本来就会以“拒绝访问/需要提升”失败，那不能当作
    // “实时存储不可用”，否则会误把后续写操作导向探测到的离线 BCD。
    if !win::is_admin() {
        return true;
    }
    match bcdedit(&["/enum", "/v"], None) {
        Ok(_) => true,
        Err(Error::NotAdmin) => true,
        Err(_) => false,
    }
}

/// 带引导文件的可移动介质：返回 `(盘符, 命中的文件)`。
///
/// 2026-12-18 现场：旧电脑两次引导故障都跟 U 盘上那份 BCD 有关——工具把启动项写进
/// U 盘，或者固件从 U 盘那份 BCD 启动，于是 OOBE 里 `BCD: File is not system store`。
/// 装机前先扫一遍，扫到就把话说明白（「U 盘上也有 BCD，建议先拔掉」），
/// 比事后从 setuperr.log 里猜便宜得多。
pub fn removable_boot_media() -> Vec<(char, String)> {
    let mut out = Vec::new();
    for c in existing_drives() {
        let root = format!("{c}:\\");
        if !win::is_removable(&root) {
            continue;
        }
        let mut hits: Vec<&str> = Vec::new();
        if Path::new(&format!("{root}bootmgr")).is_file() {
            hits.push("bootmgr");
        }
        if Path::new(&format!("{root}Boot\\BCD")).is_file() {
            hits.push("\\Boot\\BCD");
        }
        if Path::new(&format!("{root}EFI\\Microsoft\\Boot\\BCD")).is_file() {
            hits.push("\\EFI\\Microsoft\\Boot\\BCD");
        }
        if !hits.is_empty() {
            out.push((c, hits.join(" / ")));
        }
    }
    out
}

/// 选择本次操作要用的 BCD 存储。
///
/// 运行中的 Windows 里一律走**实时存储**（bcdedit 不带 `/store`）：
/// ESP 上那份 BCD 用盘符路径访问时经常直接“无法打开启动配置数据存储 / 拒绝访问”
/// ——v21 在 Hyper-V 虚拟机里实测就是 `F:\EFI\Microsoft\Boot\BCD` 打不开，
/// 而同样的命令不带 `/store` 完全正常。只有在 PE 这种拿不到实时存储的环境里，
/// 才退回按盘符探测的离线存储。
pub fn resolve_store() -> Option<PathBuf> {
    if live_available() {
        return None;
    }
    detect_store()
}

/// 备份 BCD，返回备份文件路径。
///
/// 注意：`bcdedit /export` 只支持“当前系统存储”，一旦带 `/store` 会报
/// “存储导出命令无效”。离线存储（ESP 上的 BCD）本来就是普通文件，
/// 直接按字节复制即可，这比 bcdedit 导出更可靠。
pub fn backup(dir: &Path, store: Option<&Path>) -> Result<PathBuf> {
    ensure_admin()?;
    std::fs::create_dir_all(dir).map_err(|e| Error::Run(e.to_string()))?;
    let stamp = timestamp();
    let file = dir.join(format!("bcd_backup_{stamp}.bcd"));
    match store {
        Some(src) => {
            std::fs::copy(src, &file).map_err(|e| {
                Error::Run(format!("复制 {} 失败：{e}", src.display()))
            })?;
        }
        None => {
            let s = file.display().to_string();
            bcdedit(&["/export", &s], None)?;
        }
    }
    Ok(file)
}

/// 从备份还原。
///
/// 与 [`backup`] 对称：离线存储直接覆盖文件，当前存储才用 `/import`。
pub fn restore(file: &Path, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    match store {
        Some(dst) => {
            std::fs::copy(file, dst).map_err(|e| {
                Error::Run(format!("写回 {} 失败：{e}", dst.display()))
            })?;
            Ok(())
        }
        None => {
            let s = file.display().to_string();
            bcdedit(&["/import", &s], None)?;
            Ok(())
        }
    }
}

/// 复制指定条目（模板），返回新项标识符。
/// 离线存储里没有 `{current}` 这种别名，必须传真实的 GUID。
pub fn copy_entry(template: &str, description: &str, store: Option<&Path>) -> Result<String> {
    ensure_admin()?;
    let out = bcdedit(&["/copy", template, "/d", description], store)?;
    let id = extract_guid(&out).ok_or_else(|| Error::Parse(out.clone()))?;
    // 0.6.36：**先验形状再看内容**。真机 PE 里出现过「复制成功但解析出来的不是 GUID」的
    // 情况（输出前面还带了别的花括号内容），拿这种东西去 /set device 会把错条目改坏。
    if !is_guid(&id) {
        return Err(Error::Parse(format!(
            "复制 {template} 的输出里没解析出合法标识符（拿到 {id}）：\n{out}"
        )));
    }
    Ok(id)
}

/// `{8-4-4-4-12}` 形式的 GUID 吗（只看形状，不校验语义）。
fn is_guid(s: &str) -> bool {
    let t = s.trim();
    if !(t.starts_with('{') && t.ends_with('}')) {
        return false;
    }
    let body = &t[1..t.len() - 1];
    let groups: Vec<&str> = body.split('-').collect();
    let lens = [8usize, 4, 4, 4, 12];
    groups.len() == 5
        && groups
            .iter()
            .zip(lens.iter())
            .all(|(g, n)| g.len() == *n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// 存储里现有全部标识符（小写），复制前抓一份用于「这条到底是不是新项」的判定。
fn id_snapshot(store: Option<&Path>) -> Vec<String> {
    dump_everything(store)
        .map(|v| v.iter().map(|e| e.id.to_lowercase()).collect())
        .unwrap_or_default()
}

/// 不许改写本机默认启动项。
///
/// 只看 `{bootmgr}` 的 `default`：`{current}` / `{default}` 这类别名在 `/enum /v` 里常常
/// 原样打印，拿不到真实 GUID；`default` 元素里放的是真 GUID（就是正在运行的那条）。
/// 目标 id 命中它，说明这次 `/copy` 没生成新项，改下去等于把这台机器自己的启动项换成
/// `vhd=…`，下次开机直接进 VHDX 或 0xc000000f。
///
/// 0.6.38 起**不再看 `resumeobject`**：真机上它可能就指向一条 VHDX 条目（现场
/// `…b4dd`），拿它当“默认项”会误杀正常的加项操作。
fn forbid_default_entry(id: &str, store: Option<&Path>) -> Result<()> {
    let Ok(entries) = dump_everything(store) else {
        return Ok(());
    };
    let Some(mgr) = boot_manager(&entries) else {
        return Ok(());
    };
    let Some(g) = mgr.guid_of("default").filter(|g| is_guid(g)) else {
        return Ok(());
    };
    if g.eq_ignore_ascii_case(id) {
        return Err(Error::Run(format!(
            "复制回来的标识符 {id} 就是本机默认启动项（{{bootmgr}} 的 default），\
             说明这次 /copy 没生成新项。已中止，未改动任何启动项。"
        )));
    }
    Ok(())
}

/// displayorder 里的别名换成真实 GUID：`{current}` / `{default}` 在 `/enum /v` 里可能
/// 原样打印，光按字符串比会把“已经在菜单里”的那条判成不在，于是同一条被 append 两遍
/// （0.6.35 PE 现场：菜单里 win10.vhdx 出现两次）。
fn resolve_aliases(order: &[String], real_default: Option<&str>) -> Vec<String> {
    order
        .iter()
        .map(|x| {
            if x.eq_ignore_ascii_case("{current}") || x.eq_ignore_ascii_case("{default}") {
                real_default.map_or_else(|| x.clone(), |r| r.to_string())
            } else {
                x.clone()
            }
        })
        .collect()
}

/// `{current}` / `{default}` 到底指哪一条 —— 取 `{bootmgr}` 的 `default` 元素。
///
/// 0.6.37 拿的是 `resumeobject`，2026-12-21 现场证伪：那台机器的 `resumeobject` 指向
/// `{6fffb4dd…}`（一条 VHDX 条目，因为我们先前写过 `/set resumeobject {current}`），
/// 于是别名被解析成错的 GUID，比对逻辑照旧误判。“不指定就启动的那条”只有 `default` 说得清。
fn real_current(mgr: &EntryDetail) -> Option<String> {
    mgr.guid_of("default").filter(|g| is_guid(g))
}

/// 归并 displayorder：按“解析后的身份”去重，缺了就补进末尾。
///
/// 返回 `(新表, 是否需要写回, 目标是否已在表内)`。
/// 去重是为了自愈历史现场（0.6.35 把同一条 append 了两遍，菜单里 VHDX 出现两次）。
fn merge_order(order: &[String], id: &str, current: Option<&str>) -> (Vec<String>, bool, bool) {
    let canon = |t: &str| -> String {
        if t.eq_ignore_ascii_case("{current}") || t.eq_ignore_ascii_case("{default}") {
            current.map_or_else(|| t.to_ascii_lowercase(), |c| c.to_ascii_lowercase())
        } else {
            t.to_ascii_lowercase()
        }
    };
    let want = id.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut dropped = false;
    for t in order {
        let c = canon(t);
        if seen.contains(&c) {
            dropped = true;
            continue;
        }
        seen.push(c);
        out.push(t.clone());
    }
    let present = seen.contains(&want);
    if !present {
        out.push(id.to_string());
    }
    (out, dropped || !present, present)
}

/// 一次把整个 displayorder 写死（`bcdedit /set {bootmgr} displayorder a b c`）。
///
/// 比逐条 `/addlast` 可靠：`/addlast` 是“追加”，判重一旦出错就多一条；整表覆盖写的是
/// 我们自己算好的那张表，写几次结果都一样。
fn write_display_order(order: &[String], store: Option<&Path>) -> Result<()> {
    if order.is_empty() {
        return Err(Error::Run(
            "displayorder 归并后为空，拒绝写入（会把这台机器的启动菜单清空）".into(),
        ));
    }
    let mut args: Vec<String> = vec![
        "/set".to_string(),
        "{bootmgr}".to_string(),
        "displayorder".to_string(),
    ];
    args.extend(order.iter().cloned());
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    bcdedit(&refs, store)?;
    Ok(())
}

/// 确保某条启动项在启动菜单里，并且**恰好出现一次**。
///
/// 三道关：归并去重 → 整表写回（有变化才写） → 回读数一遍。
pub fn ensure_in_display_order(id: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    if is_bcd_alias(id) {
        return Ok(());
    }
    let count_now = |store: Option<&Path>| -> Result<usize> {
        let entries = dump_all(store)?;
        let Some(mgr) = boot_manager(&entries) else {
            return Ok(0);
        };
        let cur = real_current(mgr);
        Ok(resolve_aliases(&mgr.display_order(), cur.as_deref())
            .iter()
            .filter(|x| x.eq_ignore_ascii_case(id))
            .count())
    };
    let entries = dump_all(store)?;
    let Some(mgr) = boot_manager(&entries) else {
        return Ok(());
    };
    let cur = real_current(mgr);
    let (list, changed, present) = merge_order(&mgr.display_order(), id, cur.as_deref());
    if changed {
        write_display_order(&list, store)?;
    }
    let n = count_now(store)?;
    if n == 1 {
        return Ok(());
    }
    Err(Error::Run(format!(
        "{}后回读，{id} 在启动菜单里出现 {n} 次（应为 1 次）{}",
        if present { "归并" } else { "加入菜单" },
        if n == 0 {
            "。这条启动项可能被 bcdedit 拒绝写入，请用 bcdedit /enum {bootmgr} 核对"
        } else {
            "，请手工执行 bcdedit /enum {bootmgr} 核对 displayorder"
        }
    )))
}

/// 在当前存储里复制“当前项”。
pub fn copy_current(description: &str, store: Option<&Path>) -> Result<String> {
    copy_entry("{current}", description, store)
}

/// 在离线存储里挑一个可用的启动加载器作为模板。
/// 优先取 path 里带 winload 的条目，退而求其次取第一个 device 为 partition= 的条目。
pub fn pick_loader_template(store: Option<&Path>) -> Result<String> {
    pick_loader_template_from(&list(store)?)
}

/// [`pick_loader_template`] 的纯选择内核：优先真实系统加载器，再退到普通分区设备项。
fn pick_loader_template_from(entries: &[Entry]) -> Result<String> {
    for e in entries {
        if let Some(p) = &e.path {
            if p.to_lowercase().contains("winload") {
                return Ok(e.id.clone());
            }
        }
    }
    for e in entries {
        if e.device.starts_with("partition=") {
            return Ok(e.id.clone());
        }
    }
    Err(Error::Parse(
        "存储里找不到可复制的启动加载器条目，请确认 BCD 是否指向了正确的 ESP".into(),
    ))
}

/// 目标环境到底该写 winload.efi 还是 winload.exe。
///
/// **固件类型说话**：`GetFirmwareType` 说得清就按它走（UEFI → winload.efi，
/// BIOS → winload.exe），其余判据只在问不到固件类型时才用。
///
/// 2026-12-18 现场教训：旧电脑是 Legacy/MBR，GUI 里却显示「启动文件 winload.efi」。
/// 旧版把「模板条目用 winload.efi」排在固件之前——模板是从别处（U 盘那份 BCD、
/// 或者以前在 UEFI 机器上建的条目）复制来的，条目自己写错了不该反过来带坏判定。
/// BIOS 的 bootmgr 只认 winload.exe，写成 .efi 的结果就是「选中回车一闪退回菜单」。
///
/// 判据按可信度从高到低（返回的第二项是给日志用的判定依据）：
/// 1. 固件类型（GetFirmwareType，UEFI/BIOS 都说得出时唯一权威）；
/// 2. 正在编辑的存储本身就在 `\EFI\` 下 —— 那台机器只能走 UEFI；
/// 3. 这一项自己的 path；
/// 4. 当前系统 BCD 里任意 loader 的 path；
/// 5. 扫描到 ESP（FAT + `\EFI\Microsoft\Boot\BCD`/bootmgfw.efi 等实证）。
pub fn detect_efi(id: Option<&str>, store: Option<&Path>) -> (bool, &'static str) {
    if let Some(uefi) = vhd_core::win::firmware_type() {
        return (uefi, if uefi { "固件是 UEFI" } else { "固件是 BIOS" });
    }
    let esp = store
        .is_some_and(|s| s.to_string_lossy().to_lowercase().contains("\\efi\\"));
    if esp {
        return (true, "BCD 存储在 EFI 分区上");
    }
    if let Some(id) = id {
        if let Some(p) = entry_path(id, store) {
            let l = p.to_lowercase();
            if l.ends_with("winload.efi") {
                return (true, "模板条目用 winload.efi");
            }
            if l.ends_with("winload.exe") {
                return (false, "模板条目用 winload.exe");
            }
        }
    }
    if let Ok(entries) = dump_all(None) {
        for e in &entries {
            if let Some(p) = e.get("path") {
                let l = p.to_lowercase();
                if l.ends_with("winload.efi") {
                    return (true, "当前系统 BCD 用 winload.efi");
                }
                if l.ends_with("winload.exe") {
                    return (false, "当前系统 BCD 用 winload.exe");
                }
            }
        }
    }
    // 7.4：前四级都问不到时，再用磁盘扫描里的 ESP 实证兜底；仍没有才按 BIOS。
    if !scan().esps.is_empty() {
        return (true, "扫描到 EFI 系统分区（ESP），按 UEFI 处理");
    }
    (false, "固件类型问不到，按 BIOS 处理")
}

/// 7.4：`detect_efi` 最终只能按 BIOS 兜底时，给界面/CLI 的明确告警文案。
/// 调用方手动指定了固件类型时不应再提示。
pub fn efi_fallback_warning(why: &str) -> Option<&'static str> {
    if why.contains("问不到") {
        Some(
            "固件类型查不到，已按 BIOS 处理；若菜单里看不到条目或选中后一闪退回，\
             请改用「按 UEFI 写引导」重写一次。",
        )
    } else {
        None
    }
}

/// 读单项的某个元素（bcdedit /enum 全量解析）。
fn entry_path(id: &str, store: Option<&Path>) -> Option<String> {
    dump_all(store)
        .ok()?
        .into_iter()
        .find(|e| e.id.eq_ignore_ascii_case(id))
        .and_then(|e| e.get("path").map(|s| s.to_string()))
}

/// 把某一项指向 VHD 文件。
///
/// `efi` 为 `None` 时按 [`detect_efi`] 自动判定；`Some(true)` 写 winload.efi，
/// `Some(false)` 写 winload.exe + detecthal。
pub fn point_to_vhd(id: &str, vhd: &Path, efi: Option<bool>, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    let loc = vhd_location(vhd)?;
    bcdedit(&["/set", id, "device", &format!("vhd={loc}")], store)?;
    bcdedit(&["/set", id, "osdevice", &format!("vhd={loc}")], store)?;
    let efi = efi.unwrap_or_else(|| detect_efi(Some(id), store).0);
    if efi {
        bcdedit(&["/set", id, "path", "\\Windows\\system32\\winload.efi"], store)?;
        // BIOS 专用的开关留在 UEFI 条目里会让 bootmgr 判为无效项，顺手清掉
        let _ = bcdedit(&["/deletevalue", id, "detecthal"], store);
    } else {
        bcdedit(&["/set", id, "path", "\\Windows\\system32\\winload.exe"], store)?;
        bcdedit(&["/set", id, "detecthal", "on"], store)?;
    }
    Ok(())
}

/// 从模板启动项 `/copy` 出来后，不能原样继承的“恢复/WinRE 对象引用”。
///
/// 0.6.56 现场：新建的 `{614f4033}` 从 `{current}` 复制后带着原系统的
/// `resumeobject={aca58bf4}` 与 `recoverysequence={614f4031}`，等于两个 VHD 系统共用
/// 休眠恢复和 WinRE 对象。新 VHD 首次启动前这些 GUID 不属于它，选中恢复可能回到旧系统
/// 或报对象不存在；清掉后由目标系统首次启动时自行重建。
const INHERITED_RECOVERY_KEYS: &[&str] = &["resumeobject", "recoverysequence"];

/// 只清理新条目里确实存在的继承引用；纯函数内核，便于单测。
fn inherited_recovery_keys(e: &EntryDetail) -> Vec<&'static str> {
    INHERITED_RECOVERY_KEYS
        .iter()
        .copied()
        .filter(|key| !e.val(key).trim().is_empty())
        .collect()
}

/// 删除复制模板带来的恢复引用。删除失败不回滚主流程：BCD 启动项的 device/path 已校验
/// 通过，清理属于加固；元素不存在或权限异常都不应把可用启动项删掉。
fn clear_inherited_recovery(id: &str, keys: &[String], store: Option<&Path>) {
    for key in keys {
        let _ = delete_element(id, key, store);
    }
}

/// 写完之后回读校验，返回问题列表（空 = 通过）。
///
/// 只写不读的话，“device 没落地”“UEFI 机器上写了 winload.exe”这类错误
/// 界面上仍然显示“已写入 BCD”，用户重启后只看到一闪退回菜单。这里把那几种
/// 必错情况当场抓出来。
pub fn verify_vhd_entry(id: &str, vhd: &Path, store: Option<&Path>) -> Vec<String> {
    let mut out = Vec::new();
    let want = path_tail(vhd);
    let Ok(entries) = dump_all(store) else {
        out.push("回读失败：无法枚举 BCD，请确认当前是管理员".to_string());
        return out;
    };
    let Some(e) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(id)) else {
        out.push(format!("回读失败：BCD 里找不到条目 {id}"));
        return out;
    };
    for key in ["device", "osdevice"] {
        let v = e.val(key);
        if v.trim().is_empty() {
            out.push(format!("{key} 为空 —— 条目没有指向 VHD，启动必失败"));
            continue;
        }
        let lower = v.to_lowercase();
        if !lower.contains("vhd=") {
            out.push(format!(
                "{key} = {v}\n    不是 vhd= 形式，bootmgr 会把它当普通分区引导，进不了 VHD 里的系统"
            ));
            continue;
        }
        if let Some(k) = device_vhd_key(&v) {
            if k != want {
                out.push(format!("{key} 指向 {k}，与目标 {want} 不一致"));
            }
        }
    }
    let path = e.val("path").to_lowercase();
    // 这里不能把条目自己当依据（path 就是刚写进去的，那等于自己证明自己），
    // 只看存储位置 / 当前系统 BCD。
    let (efi, why) = detect_efi(None, store);
    if efi && !path.ends_with("winload.efi") {
        out.push(format!(
            "path = {}，但判定为 UEFI（{why}）。UEFI 的 bootmgr 只加载 winload.efi，\
             写成 winload.exe 就是“选中回车一闪退回引导菜单”。",
            e.val("path")
        ));
    }
    if !efi && !path.ends_with("winload.exe") {
        out.push(format!(
            "path = {}，但判定为 BIOS（{why}），应写 winload.exe",
            e.val("path")
        ));
    }
    out
}

/// 一条 VHD 启动项的体检结果。
#[derive(Clone, Debug, Default)]
pub struct HealthItem {
    pub id: String,
    pub title: String,
    /// BCD 里写的 VHD 文件（盘符可能与本机不同，仅用于尝试读盘）
    pub vhd: Option<PathBuf>,
    pub problems: Vec<String>,
    /// 只改加载器路径就能修好时给出目标值（true = winload.efi）
    pub fix_loader: Option<bool>,
    /// 这条指向的是**已经差分子盘的父盘**时，给出那个子盘路径。
    /// 有值就要按“危险项”显示：启动进去会写坏子盘，建议删掉这条。
    pub parent_of: Option<PathBuf>,
}

/// 体检所有指向 VHD 的启动项：设备指向、加载器与固件是否匹配、差分链是否有效。
///
/// 只做判断、不改数据；要修由调用方决定（加载器路径用 [`fix_loader_path`]）。
pub fn health_check(store: Option<&Path>) -> Result<Vec<HealthItem>> {
    let mut out = Vec::new();
    // 用 /enum all：`/enum` 只列启动菜单里的条目，菜单外残留的畸形 VHD 条目
    // （正是最容易坑人的那类）用 /enum 根本看不见。
    let entries = dump_everything(store)?;
    let (efi, why) = detect_efi(None, store);
    // 目录 → 父子表，缓存起来：多条项常指向同一个目录
    let mut dirs: std::collections::HashMap<PathBuf, std::collections::HashMap<String, PathBuf>> =
        std::collections::HashMap::new();
    for e in &entries {
        let dev = e.val("device");
        let osd = e.val("osdevice");
        // 只体检 VHD 条目：device / osdevice 任一处带 vhd=
        let Some(vhd) = vhd_path_of(&dev).or_else(|| vhd_path_of(&osd)) else {
            continue;
        };
        // 只体检“真正的启动项”。BCD 里除了启动菜单项，还住着休眠恢复项
        // （Windows Resume Application，加载器 winresume.efi）和内存诊断这类条目：
        // 它们本来就不在 displayorder 里、也不该有 osdevice，加载器也不是 winload，
        // 拿启动项的标准去体检只会得到一串假警告，而且那张卡上的“改为 winload.efi”
        // 一点下去就把休眠恢复项改坏了。所以这类条目直接跳过。
        if is_non_boot_loader(&e.val("path")) {
            continue;
        }
        let mut item = HealthItem {
            id: e.id.clone(),
            title: e.title(),
            vhd: Some(vhd.clone()),
            ..Default::default()
        };
        let dev_has = dev.to_lowercase().contains("vhd=");
        let osd_has = osd.to_lowercase().contains("vhd=");
        if !dev_has {
            item.problems.push(format!(
                "device = {}，不是 vhd= 形式；bootmgr 会按普通分区引导，进不了 VHD 里的系统",
                if dev.trim().is_empty() { "（空）" } else { dev.as_str() }
            ));
        }
        if !osd_has {
            item.problems.push(format!(
                "osdevice = {}，不是 vhd= 形式；即使加载器启动，也找不到 VHD 里的系统盘",
                if osd.trim().is_empty() { "（空）" } else { osd.as_str() }
            ));
        }
        if dev_has && osd_has {
            let a = device_vhd_key(&dev);
            let b = device_vhd_key(&osd);
            if a.is_some() && b.is_some() && a != b {
                item.problems.push(format!(
                    "device 与 osdevice 指向不同文件：{} / {}",
                    a.unwrap_or_default(),
                    b.unwrap_or_default()
                ));
            }
        }
        let path = e.val("path").to_lowercase();
        if efi && !path.ends_with("winload.efi") {
            item.problems.push(format!(
                "加载器是 {}，但这台机器是 UEFI（{why}）：UEFI 的 bootmgr 只加载 \
                 winload.efi，选中该条目会一闪退回启动菜单",
                e.val("path")
            ));
            item.fix_loader = Some(true);
        } else if !efi && !path.ends_with("winload.exe") {
            item.problems.push(format!(
                "加载器是 {}，但这台机器是 BIOS（{why}），应写 winload.exe",
                e.val("path")
            ));
            item.fix_loader = Some(false);
        }
        // 非标准卷定位限定符：`locate=custom:N` 里的 N 是 BCD 元素类型号，
        // 合法值只有两个 —— device 用 0x12000002，osdevice 用 0x22000002
        // （实测两种都能正常启动，Windows 自己写的项两种都用过）。
        // 出现 `custom:1` 这种小编号，说明这条项不是 bcdedit 正常写的（外部工具直接
        // 写 BCD，或从别的条目复制后被污染），卷可能定位到错的盘上，选中它会去引导
        // 别人的系统 —— 这正是“选了 VHD 项却进了 C 盘系统”最可能的来源。
        for key in ["device", "osdevice"] {
            if let Some(n) = locate_custom_n(&e.val(key)) {
                if !matches!(n.as_str(), "12000002" | "22000002") {
                    item.problems.push(format!(
                        "{key} 带了非标准卷定位限定符 locate=custom:{n}（正常是 \
                         12000002 或 22000002）。这条项不是 bcdedit 正常写出来的，\
                         bootmgr 可能定位到别的卷，建议删掉用“加入启动菜单”重加"
                    ));
                }
            }
        }
        // 菜单可见性：BCD 里有、displayorder 里没有，开机菜单就不会出现这一项
        if let Some(mgr) = boot_manager(&entries) {
            if !mgr
                .display_order()
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&e.id))
            {
                item.problems.push(
                    "不在启动菜单（{bootmgr} 的 displayorder）里：开机菜单看不到这一项，\
                     设成默认也不会被启动；在“启动管理”里用上移/下移保存一次顺序即可补上"
                        .to_string(),
                );
            }
        }
        // 文件是否存在：本机找不到 ≠ 一定错（盘符会随引导环境变化），但必须报出来
        if vhd.is_file() {
            for p in vhd_core::chain_problems(&vhd) {
                item.problems.push(p);
            }
            // 父盘：这条项一旦被启动，写进去的东西会让所有子盘当场作废
            let child = vhd.parent().and_then(|d| {
                let m = dirs
                    .entry(d.to_path_buf())
                    .or_insert_with(|| children_in_dir(d));
                parent_lookup(m, &vhd)
            });
            if let Some(c) = child {
                item.parent_of = Some(c.clone());
                item.problems.push(format!(
                    "这条指向的是父盘：{} 是从它差分出来的子盘。差分盘靠“创建时的父盘快照”\
                     过日子，启动进这条会把新内容写进父盘，子盘（可能不止一个）立刻失效。\
                     建议删掉这条，只保留子盘的引导项",
                    c.display()
                ));
            }
        } else {
            // 同一句“在本机找不到”混着两种完全不同的情况：盘符不在了（换系统后盘符会变，
            // 文件其实好好的，删条目就是误删），和文件真被删了（留着只会 0xc000000f）。
            match drive_exists(&vhd) {
                Some(false) => {
                    let letter = drive_letter(&vhd).unwrap_or('?');
                    item.problems.push(format!(
                        "指向的文件在本机找不到：{} —— 但盘符 {letter}: 在本机不存在，\
                         多半是换了系统后盘符变了（这个 vhdx 现在可能挂在别的字母上）。\
                         先去「此电脑」核一下文件，别急着删这条",
                        vhd.display()
                    ))
                }
                _ => item.problems.push(format!(
                    "指向的文件在本机找不到：{}。注意盘符是按当前环境算的，PE 里加的项要在 PE 里\
                     核对；确认文件已改名/删除，就删掉这条，否则选中它只会报 0xc000000f",
                    vhd.display()
                )),
            }
        }
        if !item.problems.is_empty() {
            out.push(item);
        }
    }
    Ok(out)
}

/// 只改加载器路径（不动 device / osdevice），用于体检后的一键修正。
pub fn fix_loader_path(id: &str, efi: bool, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    if efi {
        bcdedit(&["/set", id, "path", "\\Windows\\system32\\winload.efi"], store)?;
        let _ = bcdedit(&["/deletevalue", id, "detecthal"], store);
    } else {
        bcdedit(&["/set", id, "path", "\\Windows\\system32\\winload.exe"], store)?;
        bcdedit(&["/set", id, "detecthal", "on"], store)?;
    }
    Ok(())
}

/// 这条 BCD 条目的加载器是不是“非启动项”：休眠恢复 / 内存诊断 / 引导管理器本身。
///
/// 判定只看文件名。`winresume.efi|exe` 是 Windows Resume Application（休眠恢复项），
/// 它在 BCD 里的形态本来就与启动菜单项不同：不在 displayorder 里、没有 osdevice、
/// 加载器也不是 winload。拿启动项的标准去体检它只会得到三条假警告，而卡片上那个
/// “改为 winload.efi”一旦点下去会把休眠恢复项改坏。
fn is_non_boot_loader(path: &str) -> bool {
    let p = path.trim().to_lowercase();
    let file = p.rsplit(['\\', '/']).next().unwrap_or("");
    matches!(
        file,
        "winresume.efi" | "winresume.exe" | "memtest.exe" | "bootmgr" | "bootmgr.efi"
    )
}

/// Windows 自带对象（“继承对象”）的中文身份说明。
///
/// 2026-12-21 现场：勾「全部对象」后列表里冒出一条「Windows 10 75ebbe48」，
/// 用户第一反应是“重复项/该不该删”。它其实是休眠恢复对象（winresume + hiberfil.sys），
/// 每个 Windows 都有，不在 displayorder 里，删了只会丢掉休眠恢复这条路。
/// 这类对象不该被当成垃圾：返回 Some 时 GUI 标「系统」标记并在右栏写明身份与后果。
///
/// 判据分两路：知名 GUID（bcdedit 的固定系统对象）优先，其次看加载器文件名兜住
/// 动态 GUID 的休眠恢复对象。
pub fn system_object_kind(e: &EntryDetail) -> Option<&'static str> {
    // bcdedit 里这些 GUID 是固定不变的（{bootmgr}/{memdiag}/{emssettings}/…）
    const KNOWN: [(&str, &str); 9] = [
        ("{9dea862c-5cdd-4e70-acc1-f32b344d4795}", "启动管理器（菜单与默认项的容器）"),
        ("{b2721d73-1db4-4c62-bf78-c548a880142d}", "内存诊断"),
        ("{0ce4991b-e6b3-4b16-b23c-5e0d9250e5d9}", "EMS 串口紧急管理设置"),
        ("{4636856e-540f-4170-a130-a84776f4c654}", "调试器设置"),
        ("{5189b25c-5558-4bf2-bca4-289b11bd29e2}", "RAM 故障转储"),
        ("{7ea2e1ac-2e61-4728-aaa3-896d9d0a9f0e}", "全局设置"),
        ("{6efb52bf-1766-41db-a6b3-0ee5eff72bd7}", "启动加载器设置"),
        ("{7ff607e0-4395-11db-b0de-0800200c9a66}", "hypervisor 设置"),
        ("{1afa9c49-16ab-4a5c-901b-212802da9460}", "恢复加载器设置"),
    ];
    let id = e.id.to_ascii_lowercase();
    for (gid, name) in KNOWN {
        if id == gid {
            return Some(name);
        }
    }
    // 动态 GUID 的系统对象：只能看加载器
    let p = e.val("path").trim().to_lowercase();
    let file = p.rsplit(['\\', '/']).next().unwrap_or("");
    match file {
        "winresume.exe" | "winresume.efi" => Some("休眠恢复（winresume + hiberfil.sys）"),
        "memtest.exe" => Some("内存诊断"),
        "bootmgr" | "bootmgr.efi" => Some("启动管理器程序"),
        _ => None,
    }
}

/// 路径的盘符（`C:\a\b.vhdx` -> `Some('C')`）；UNC / 卷 GUID 路径返回 None。
fn drive_letter(p: &Path) -> Option<char> {
    match p.components().next()? {
        std::path::Component::Prefix(pre) => match pre.kind() {
            std::path::Prefix::Disk(c) | std::path::Prefix::VerbatimDisk(c) => {
                Some((c as char).to_ascii_uppercase())
            }
            _ => None,
        },
        _ => None,
    }
}

/// 这个路径的盘符根在本机存不存在；不是盘符路径（UNC / 卷 GUID）返回 None。
///
/// 用来把“盘符不在了”和“文件真被删了”分开：换系统后盘符会变，前者不该删条目。
fn drive_exists(p: &Path) -> Option<bool> {
    let letter = drive_letter(p)?;
    Some(Path::new(&format!("{letter}:\\")).exists())
}

/// `vhd=[C:]\vhd\a.vhdx,locate=...` -> `C:\vhd\a.vhdx`（拿不到就 None）
fn vhd_path_of(v: &str) -> Option<PathBuf> {    let lower = v.to_lowercase();
    let pos = lower.find("vhd=[")?;
    let rest = &v[pos + 5..];
    let end = rest.find(']')?;
    let drive = &rest[..end]; // C:
    let tail = rest[end + 1..].split(',').next().unwrap_or("");
    if drive.is_empty() || tail.is_empty() {
        return None;
    }
    Some(PathBuf::from(format!("{drive}{tail}")))
}

/// 从映像版本名里取出系统简称，用于菜单名。
///
/// `Windows 10 企业版 2016 长期服务版` → `Windows 10`；`Windows 11 Pro` → `Windows 11`；
/// 认不出是哪个版本号就当 `Windows` 处理，绝不把整串“企业版 2016 长期服务版”塞进菜单。
pub fn windows_short_name(full: &str) -> String {
    let lower = full.to_lowercase();
    if let Some(i) = lower.find("windows") {
        let rest = &full[i + "windows".len()..];
        let tok = rest.split_whitespace().next().unwrap_or("");
        let ver = tok.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.');
        if matches!(ver, "7" | "8" | "8.1" | "10" | "11") {
            return format!("Windows {ver}");
        }
        if rest.trim_start().to_lowercase().starts_with("server") {
            return "Windows Server".to_string();
        }
    }
    "Windows".to_string()
}

/// 菜单名统一格式：`{系统名} {VHD|VHDX} [{文件名}]`，例如 `Windows 10 VHDX [win11.vhdx]`。
///
/// 用户 2026-12-17 要求：“vhd 系统的引导项，系统名称后面增加 vhd 或 vhdx 字样”，
/// 这样启动菜单里一眼能分出哪个是 VHD 系统、哪个是宿主自己的系统。
///
/// 传入的描述会先归一化：去掉结尾已有的 `[文件名]` 段和已有的 `VHD`/`VHDX` 标记，
/// 再按当前 VHD 文件重新拼，避免出现 `Windows 10 VHDX [a.vhdx] VHDX [a.vhdx]`。
pub fn vhd_menu_name(sys_name: &str, vhd: &Path) -> String {
    let file = vhd
        .file_name()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let kind = match vhd
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .as_deref()
    {
        Some("vhdx") => "VHDX",
        _ => "VHD",
    };

    let mut name = sys_name.trim().to_string();
    // 去掉结尾的 [文件名] 段（以前生成的描述就是这种）
    loop {
        let trimmed = name.trim_end();
        if !trimmed.ends_with(']') {
            break;
        }
        match trimmed.rfind('[') {
            Some(open) => {
                name = trimmed[..open].trim_end().to_string();
            }
            None => break,
        }
    }
    // 去掉结尾已有的 VHD / VHDX 标记（大小写都认）
    loop {
        let up = name.to_uppercase();
        let mut cut = false;
        for tag in ["VHDX", "VHD"] {
            if up.ends_with(tag) {
                let keep = name.len() - tag.len();
                name = name[..keep].trim_end().to_string();
                cut = true;
                break;
            }
        }
        if !cut {
            break;
        }
    }
    if name.is_empty() {
        name = "Windows".to_string();
    }
    if file.is_empty() {
        format!("{name} {kind}")
    } else {
        format!("{name} {kind} [{file}]")
    }
}

/// 复制前后快照的差集（GUID 比较忽略大小写）。
fn added_snapshot_ids(before: &[String], after: &[String]) -> Vec<String> {
    after
        .iter()
        .filter(|x| !before.iter().any(|b| b.eq_ignore_ascii_case(x)))
        .cloned()
        .collect()
}

/// 0.6.35/0.6.36：决定 `/copy` 后真正该改的新条目。
///
/// `/copy` 文本里的 GUID 不能全信；快照读不出来（`before` 为空）时才退回解析值。
/// 有快照时必须恰好新增一条，0 条或多条都中止，避免改写正在使用的启动项。
fn choose_copied_id(
    parsed: &str,
    template: &str,
    before: &[String],
    after: &[String],
) -> Result<String> {
    if before.is_empty() {
        return Ok(parsed.to_string());
    }
    let added = added_snapshot_ids(before, after);
    match added.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(Error::Run(format!(
            "复制 {template} 后存储里没有新增任何条目（/copy 返回 {parsed}）。\
             已中止，未改动任何启动项。"
        ))),
        many => Err(Error::Run(format!(
            "复制 {template} 后新增了 {} 条，无法确定该改哪一条（{}）。\
             已中止，未改动任何启动项。",
            many.len(),
            many.join(" ")
        ))),
    }
}

/// 一步到位：复制一个启动加载器条目 -> 指向 VHD -> 返回标识符。
pub fn add_vhd_entry(
    vhd: &Path,
    description: &str,
    efi: Option<bool>,
    store: Option<&Path>,
) -> Result<String> {
    // 差分（子）盘不做硬拦截：UEFI 下到底行不行取决于固件/系统版本，交给调用方提示。
    //
    // 但“文件存不存在”必须硬拦：实测 `bcdedit /set device vhd=[D:]\vhd\x.vhdx`
    // 完全不检查文件，写进去就是条死项；这种项在启动菜单里点下去要么报 0xc000000f，
    // 要么去引导别的卷上的系统，用户只会以为“工具加了个假启动项”。
    if !vhd.is_file() {
        return Err(Error::Run(format!(
            "目标文件不存在：{}（盘符要按“加入引导菜单后那个环境”来算，PE 里加的项要在 PE 里核对）",
            vhd.display()
        )));
    }
    // 已经是别人的父盘：一律不加，且不是“警告”而是拒绝。
    //
    // 差分盘的子盘记着“创建时父盘的样子”，父盘只要被启动写过一次，所有子盘同时失效
    // （轻则启动蓝屏，重则整条链作废）。扫描目录时父子盘并排躺着，用户很容易把父盘
    // 一起勾进去，之后随手选中它启动就自己毁掉了差分体系，而这一步没有任何提示。
    if let Some(child) = parent_of_some_child(vhd) {
        return Err(Error::Run(format!(
            "{} 已经差分出了子盘（{}），不能再把父盘加进启动菜单：\
             一旦启动进入父盘并写入，那张子盘和它下面所有子盘会立刻失效。\
             要加就加子盘本身的引导项。",
            vhd.display(),
            child.display()
        )));
    }
    // 操作离线存储（比如 ESP 上的 BCD）时没有 {current} 别名，只能挑真实条目做模板
    let template = if store.is_some() {
        pick_loader_template(store)?
    } else {
        "{current}".to_string()
    };
    // 菜单名统一成「系统名 VHD/VHDX [文件名]」：所有生成启动项的地方都走这一条
    let description = vhd_menu_name(description, vhd);
    // 复制前先记下存储里已有的标识符（0.6.36 起）。
    //
    // 0.6.35 虚拟机 PE 现场：一次批量加两张不同 VHDX，两条「已添加」打印出**同一个**
    // 标识符 `{6fffb4dd-…}`，displayorder 从 1 项变成 3 项。
    // 事后的 `/enum all` 真相是：两条都建对了（`…b4dd`→D:\vhd\win10.vhdx、`…b4de`→
    // E:\vhd\Win10ltsc.vhdx，只差最后一位），但工具从 `/copy` 输出里解析到的两次都是
    // `…b4dd`，于是 append 也写了旧 id —— 菜单里 win10.vhdx 出现两遍，LTSC 那条压根
    // 没进菜单。结论：**新项的标识符不能信 `/copy` 的输出**，一律以“复制前后的差集”为准。
    let before_ids = id_snapshot(store);
    // PE 里 `{current}` 这个别名并不存在（哪怕 bcdedit 能打开存储），复制会直接报
    // “指定的项标识符无效 / 参数错误”。这时退回“从存储里真实存在的加载器条目复制”。
    let parsed = match copy_entry(&template, &description, store) {
        Ok(id) => id,
        Err(e) if template == "{current}" => {
            let alt = pick_loader_template(store)?;
            copy_entry(&alt, &description, store).map_err(|e2| {
                Error::Run(format!(
                    "复制 {template} 失败（{e}）；改用 {alt} 仍失败（{e2}）"
                ))
            })?
        }
        Err(e) => return Err(e),
    };
    // 以差集定新项：只新建了一条就用它；一条都没新增说明这次 /copy 没落地
    // （PE 里出现过“返回了 id 却什么都没建”），必须中止 —— 绝不能拿那个 id 去
    // /set device，那会把一条正在用的启动项改坏。
    let after_ids = id_snapshot(store);
    let id = choose_copied_id(&parsed, &template, &before_ids, &after_ids)?;
    // 这条要是本机默认启动项（`{bootmgr}` 的 default / resumeobject 指向它），说明
    // /copy 没生成新项 —— 改它等于把这台机器自己的系统启动项改成 vhd=…，下次开机会
    // 进到 VHDX 里、或者直接 0xc000000f。
    forbid_default_entry(&id, store)?;
    if let Err(e) = point_to_vhd(&id, vhd, efi, store) {
        // 半成品条目立刻回滚，避免留下指向错误的启动项
        let _ = delete(&id, store);
        return Err(e);
    }
    // 双端确认：只改 device 不动 osdevice 的条目，启动时加载器会去 osdevice 那个分区
    // 找 \Windows，结果是“选了 VHD 项却进了另一个系统”，而且界面上完全看不出异常
    // （GUI 编辑器连 osdevice 输入框都没有）。这里只查这一件事，固件/path 的判定留给
    // 调用方的 verify_vhd_entry，避免显式指定 BIOS/UEFI 时被自动判定误杀。
    let want = device_vhd_key(&format!(
        "vhd={}",
        vhd_location(vhd).unwrap_or_default()
    ));
    let mut bad: Vec<String> = Vec::new();
    let mut inherited_keys: Vec<String> = Vec::new();
    match reread_entry(&id, store) {
        Ok(e) => {
            for key in ["device", "osdevice"] {
                let v = e.val(key);
                if !v.to_lowercase().contains("vhd=") {
                    bad.push(format!(
                        "{key} = {}，不是 vhd= 形式",
                        if v.trim().is_empty() { "（空）" } else { v.as_str() }
                    ));
                } else if device_vhd_key(&v) != want {
                    bad.push(format!("{key} = {v}，指向的文件与目标不一致"));
                }
            }
            inherited_keys = inherited_recovery_keys(&e)
                .into_iter()
                .map(str::to_string)
                .collect();
        }
        Err(e) => bad.push(format!("回读失败：{e}")),
    }
    if !bad.is_empty() {
        let _ = delete(&id, store);
        return Err(Error::Run(format!(
            "写入后的条目不可用，已回滚：{}",
            bad.join("；")
        )));
    }
    // 设备指向校验通过后，再清掉从模板继承的休眠恢复 / WinRE 引用。
    clear_inherited_recovery(&id, &inherited_keys, store);
    // 菜单顺序：`bcdedit /copy` 多数情况会自己把新项追加进 {bootmgr} displayorder，
    // 但离线存储 / 从容器型条目复制出来的情况下不会。0.6.38 起统一走“归并去重 + 整表
    // 写回 + 回读断言”：不但保证新项在里面，还顺手把历史上重复的项清掉。
    if let Err(e) = ensure_in_display_order(&id, store) {
        let _ = delete(&id, store);
        return Err(Error::Run(format!(
            "启动项写好了但没能正确加进启动菜单（displayorder），已回滚：{e}"
        )));
    }
    Ok(id)
}

/// 差分盘建好后立刻接管引导：给子盘建启动项，并把指向父盘的条目删掉。
///
/// 用户 2026-12-17 指出的风险：建完差分后如果没及时给子盘加引导项、菜单里还指着父盘，
/// 用户随手重启进了父盘，父盘被写一次（时间戳一变），这张子盘和它下面所有子盘立刻全部作废，
/// 而这一步没有任何提示。所以“建差分”必须顺手把引导改到位，不能留给用户记。
///
/// 顺序严格是：**先**给子盘建条目并做回读校验（`add_vhd_entry` 内部完成），
/// **再**删父盘条目；父盘原来是默认项的话，把子盘改成默认。
/// 子盘条目建不成功就直接返回错误、一条父盘条目都不删 —— 宁可两条都在让用户自己选，
/// 也不能出现“菜单里没有任何一条指得对”的状态。
pub fn adopt_child_entry(
    parent: &Path,
    child: &Path,
    store: Option<&Path>,
    log: &mut Vec<String>,
) -> Result<String> {
    ensure_admin()?;
    let parent_key = vhd_location(parent)
        .map(|loc| device_vhd_key(&format!("vhd={loc}")).unwrap_or_default())
        .unwrap_or_default();
    if parent_key.is_empty() {
        return Err(Error::Run(format!(
            "读不到父盘的 BCD 位置写法：{}（父盘必须在本机固定盘符上）",
            parent.display()
        )));
    }
    let entries = dump_all(store)?;
    let default_id = boot_manager(&entries)
        .and_then(|m| m.guid_of("default"))
        .unwrap_or_default();
    let parents: Vec<(String, String)> = entries
        .iter()
        .filter(|e| entry_vhd_key(e).as_deref() == Some(parent_key.as_str()))
        .map(|e| (e.id.clone(), e.title()))
        .collect();
    // 子盘的系统名沿用父盘那条的名字（`Windows 10 VHDX [win10.vhdx]` 会归一化成
    // `Windows 10 VHDX [win10_V1.vhdx]`），父盘没条目时退回 `Windows`。
    let sys_name = parents
        .first()
        .map(|(_, t)| t.clone())
        .unwrap_or_else(|| "Windows".to_string());
    let desc = vhd_menu_name(&sys_name, child);

    let (efi, why) = detect_efi(None, store);
    log.push(format!(
        "[差分] 给子盘建启动项：{desc}（{}，依据：{why}）",
        if efi { "UEFI / winload.efi" } else { "BIOS / winload.exe" }
    ));
    // 重复“删掉子盘再重建”的情况：子盘可能已经有条目（上一次建的），复用而不是再建一条。
    let id = if let Some(existing) = find_vhd_entry(child, store) {
        log.push(format!("[差分] 子盘已有启动项 {existing}，复用并改名"));
        if let Err(e) = set_description(&existing, &desc, store) {
            log.push(format!("[警告] 子盘启动项改名失败：{e}"));
        }
        if let Err(e) = ensure_in_display_order(&existing, store) {
            log.push(format!("[警告] 子盘启动项没能正确加进启动菜单：{e}"));
        }
        existing
    } else {
        add_vhd_entry(child, &desc, Some(efi), store)?
    };
    log.push(format!("[差分] 已建子盘启动项 {id}（{desc}）"));

    if parents.is_empty() {
        log.push("[差分] 父盘原来没有启动项，只加了子盘这一条".to_string());
        return Ok(id);
    }
    let mut was_default = false;
    let mut removed = 0usize;
    for (pid, ptitle) in &parents {
        if pid.eq_ignore_ascii_case(&id) {
            continue;
        }
        if !default_id.is_empty() && pid.eq_ignore_ascii_case(&default_id) {
            was_default = true;
        }
        match delete(pid, store) {
            Ok(()) => {
                removed += 1;
                log.push(format!("[差分] 已删除指向父盘的启动项 {pid}（{ptitle}）"));
            }
            Err(e) => log.push(format!("[警告] 删除父盘启动项 {pid} 失败：{e}")),
        }
    }
    if was_default {
        match set_default(&id, store) {
            Ok(()) => log.push("[差分] 原来的默认项是父盘，已把子盘设为默认".to_string()),
            Err(e) => log.push(format!("[警告] 把子盘设为默认项失败：{e}")),
        }
    }
    if removed == 0 && !parents.is_empty() {
        log.push("[警告] 父盘的启动项一条都没删掉，菜单里还留着指向父盘的条目".to_string());
    }
    Ok(id)
}

/// 同一张 VHD 上多余的那几条引导（保留默认项；没有默认项就留第一条）。
///
/// bcdboot 每重建一次引导就多留一条指向同一个 `.vhdx` 的项，上一次失败的安装也会剩一条，
/// 于是启动菜单里出现两条一模一样的系统（2026-12-17 现场：f9cbc1aa 默认、fa0c20da 标重复）。
pub fn extra_same_vhd(entries: &[EntryDetail], want: &str, default_id: &str) -> Vec<String> {
    let ids: Vec<&EntryDetail> = entries
        .iter()
        .filter(|e| !want.is_empty() && entry_vhd_key(e).as_deref() == Some(want))
        .collect();
    if ids.len() < 2 {
        return Vec::new();
    }
    let keep = ids
        .iter()
        .find(|e| !default_id.is_empty() && e.id.eq_ignore_ascii_case(default_id))
        .map_or(ids[0].id.as_str(), |e| e.id.as_str());
    ids.iter()
        .filter(|e| !e.id.eq_ignore_ascii_case(keep))
        .map(|e| e.id.clone())
        .collect()
}

pub fn delete(id: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/delete", id], store)?;
    Ok(())
}

/// 只读回一条条目（`bcdedit /enum {id} /v`），用于写完立刻自检。
fn reread_entry(id: &str, store: Option<&Path>) -> Result<EntryDetail> {
    let text = bcdedit(&["/enum", id, "/v"], store)?;
    parse_details(&text)
        .into_iter()
        .next()
        .ok_or_else(|| Error::Parse(text.clone()))
}

/// `vhd=[C:]\vhd\a.vhdx,locate=custom:12000002` -> `\vhd\a.vhdx`
#[allow(dead_code)]
fn device_tail(device: &str) -> Option<String> {
    let rest = &device[device.find("vhd=[")? + 5..];
    let end = rest.find(']')?;
    Some(rest[end + 1..].to_lowercase())
}

/// `C:\vhd\a.vhdx` -> `\vhd\a.vhdx`（盘符会随引导环境变化，比较时必须忽略）
fn path_tail(path: &Path) -> String {
    let s = path.to_string_lossy().to_lowercase();
    match s.find(':') {
        Some(i) => s[i + 1..].to_string(),
        None => s,
    }
}

/// 从条目的 device / osdevice / sourcedevice 里抽出 VHD 路径尾巴（忽略盘符）。
///
/// 不能只看 `device`：真实机器上常见 `device=partition=C:` + `osdevice=vhd=[C:]\vhd\x.vhdx`
/// 的组合，只看 device 就判不出是同一个 VHD，于是重复添加。
pub fn entry_vhd_key(e: &EntryDetail) -> Option<String> {
    for key in ["device", "osdevice", "sourcedevice"] {
        let Some(v) = e.get(key) else {
            continue;
        };
        if let Some(k) = device_vhd_key(v) {
            return Some(k);
        }
    }
    None
}

/// 从单个元素值里抽 VHD 路径尾巴：`vhd=[C:]\vhd\a.vhdx,locate=...` -> `\vhd\a.vhdx`
pub fn device_vhd_key(v: &str) -> Option<String> {
    let lower = v.to_lowercase();
    let pos = lower.find("vhd=")?;
    let rest = &v[pos + 4..];
    let raw = rest.split(',').next().unwrap_or(rest).trim();
    // [C:]\vhd\sys1.vhdx -> C:\vhd\sys1.vhdx
    let p = raw.trim_start_matches('[').replace(":]", ":");
    Some(path_tail(Path::new(&p)))
}

/// device 字符串里的 VHD 完整路径（带盘符）。
///
/// [`device_vhd_key`] 给的是去掉盘符的尾巴（比较“是不是同一个盘”时用得上，换盘符也不受影响），
/// 但要真去读那个文件、判断它是不是父盘，就必须带盘符，用这个。
pub fn device_vhd_path(v: &str) -> Option<PathBuf> {
    vhd_path_of(v)
}

/// 取出 `locate=custom:N` 里的 N（原样字符串）。
///
/// bcdedit 打印的 `custom:` 后面是 BCD 元素类型，VHD 设备元素是 `12000002`。
/// 别的小编号都不是正常写入产物，见 `health_check` 里的用法。
pub fn locate_custom_n(v: &str) -> Option<String> {
    const KEY: &str = "locate=custom:";
    let lower = v.to_lowercase();
    let pos = lower.find(KEY)?;
    let rest = &v[pos + KEY.len()..];
    let n: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    if n.is_empty() {
        None
    } else {
        Some(n)
    }
}

/// 查找已经指向同一个 VHD 的启动项，返回其标识符（用于防止重复添加）。
pub fn find_vhd_entry(vhd: &Path, store: Option<&Path>) -> Option<String> {
    let want = path_tail(vhd);
    // 0.6.40：先查 `/enum /v`，查不到再翻 `/enum all /v`。
    //
    // 2026-12-21 PE 现场：把 displayorder 写脏（把 win10 那条写两遍）之后，LTSC 的
    // `{9ea29032-…}` 被挤出菜单，`/enum /v` 就看不见它了，于是工具以为 LTSC 没有
    // 引导项，又新建了一条 `{9ea29033-…}` —— 同一个 VHDX 在存储里留下两条。
    // 菜单外的条目只有 `/enum all` 列得出来，所以这里必须补一层兜底。
    let hit = |entries: Vec<EntryDetail>| vhd_id_in(&entries, &want);
    if let Ok(v) = dump_all(store) {
        if let Some(id) = hit(v) {
            return Some(id);
        }
    }
    dump_everything(store).ok().and_then(hit)
}

/// 在给定条目集合里找指向该 VHD 的那条（`find_vhd_entry` 的纯函数内核，便于测试）。
///
/// 0.6.54：只认**启动加载器**。休眠恢复项（winresume）的 `device` 里同样带 `vhd=`，
/// 拿它当“这个 VHD 已经有引导项”会直接跳过补加菜单，装完的系统在菜单里看不到。
fn vhd_id_in(entries: &[EntryDetail], want: &str) -> Option<String> {
    entries
        .iter()
        .find(|e| {
            !is_non_boot_loader(&e.val("path")) && entry_vhd_key(e).as_deref() == Some(want)
        })
        .map(|e| e.id.clone())
}

/// 找出指向同一个 VHD 的重复启动项，返回 `(保留的 id, 多余的 id)` 列表。
///
/// 保留规则：默认启动项优先，否则保留先出现的那条。
///
/// 0.6.54：**休眠恢复项不参与**。2026-12-22 现场（Win7 宿主里装 Win10 到 VHDX）：
/// 新系统的休眠恢复项 `aca58bf4` 与它的启动项 `aca58bf5` 都写着同一个 `vhd=`，
/// 结果「清理重复 1」把它算成了重复项——点下去删掉的是新系统自己的休眠恢复项，
/// 还让 `{bootmgr}` 的 `resumeobject` 悬空（正是 0.6.50 体检专门抓的那种）。
pub fn duplicate_pairs(entries: &[EntryDetail], default_id: &str) -> Vec<(String, String)> {
    let mut first: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for e in entries {
        if e.is_manager() {
            continue;
        }
        // 休眠恢复项 / 内存诊断 / 引导管理器程序都不是菜单项，不能当“同一 VHD 的重复引导”
        if is_non_boot_loader(&e.val("path")) {
            continue;
        }
        let Some(key) = entry_vhd_key(e) else {
            continue;
        };
        match first.get(&key).cloned() {
            None => {
                first.insert(key, e.id.clone());
            }
            Some(prev) => {
                if !default_id.is_empty() && e.id.eq_ignore_ascii_case(default_id) {
                    out.push((e.id.clone(), prev));
                    first.insert(key, e.id.clone());
                } else {
                    out.push((prev, e.id.clone()));
                }
            }
        }
    }
    out
}

/// 删除重复的 VHD 启动项，返回删除条数。
pub fn remove_duplicates(store: Option<&Path>, log: &mut Vec<String>) -> Result<usize> {
    ensure_admin()?;
    // 0.6.40：用 `/enum all` 而不是 `/enum /v` —— 指向同一 VHD 的重复项里，常常有一条
    // 已经被挤出菜单（现场就是 `9ea29032` 这种孤儿），`/enum /v` 根本列不出来，清不到。
    let entries = dump_everything(store)?;
    let default_id = boot_manager(&entries)
        .and_then(|m| m.guid_of("default"))
        .unwrap_or_default();
    // 0.6.41：菜单里那条不能删。`/enum all` 的枚举顺序跟菜单顺序无关，按“先出现就保留”
    // 很容易把**在菜单里**的那条删掉、留下孤儿 —— 开机菜单立刻指向一个已被删除的标识符。
    // 所以按 displayorder 再纠一次方向。
    let order = boot_manager(&entries)
        .map(|m| resolve_aliases(&m.display_order(), real_current(m).as_deref()))
        .unwrap_or_default();
    let pairs = duplicate_pairs(&entries, &default_id);
    let mut menu = order.clone();
    let mut gone: Vec<String> = Vec::new();
    let mut n = 0usize;
    for (keep, dup) in &pairs {
        let (keep, dup) = pick_keep(keep, dup, &order);
        // 0.6.42：两条都在菜单里时（0.6.29 那种“新建启动项”会把新条目也写进 displayorder），
        // 删掉对象后 displayorder 里就留一个指向空气的标识符 —— 开机菜单多一行点不进的项。
        // 所以先把 dup 从菜单摘掉写回，再删对象：中途出事也只会多一条孤儿，不会留死条目。
        let (next, changed) = drop_from_menu(&menu, dup);
        if changed {
            write_display_order(&next, store)?;
            menu = next;
        }
        log.push(format!("删除重复项 {dup}（保留 {keep}）"));
        delete_entry(dup, store)?;
        if changed {
            log.push(format!("并从启动菜单移除 {dup}"));
        }
        gone.push(dup.to_string());
        n += 1;
    }
    if !gone.is_empty() && !menu.is_empty() {
        // 回读断言：菜单里不许再有刚删掉的标识符，否则等于留了个点不进去的菜单行
        let after = boot_manager(&dump_all(store)?)
            .map(|m| resolve_aliases(&m.display_order(), real_current(m).as_deref()))
            .unwrap_or_default();
        let left: Vec<&String> = gone
            .iter()
            .filter(|g| after.iter().any(|x| x.eq_ignore_ascii_case(g)))
            .collect();
        if left.is_empty() {
            log.push(format!("[复核] 启动菜单 {} 项，已无被删条目", after.len()));
        } else {
            log.push(format!(
                "[复核] 启动菜单里仍残留被删标识符 {} 条，请手工核对 displayorder",
                left.len()
            ));
        }
    }
    Ok(n)
}

/// 从菜单表里摘掉某一条（0.6.42）。返回 `(新表, 是否真的摘掉过)`。
fn drop_from_menu(order: &[String], id: &str) -> (Vec<String>, bool) {
    let out: Vec<String> = order
        .iter()
        .filter(|x| !x.eq_ignore_ascii_case(id))
        .cloned()
        .collect();
    let changed = out.len() != order.len();
    (out, changed)
}

/// 重复项里该删哪条：优先保留**在启动菜单里**的那条。
///
/// 两条都在菜单里或都不在时，按 `duplicate_pairs` 给的原始次序（先出现 / 默认项优先）。
fn pick_keep<'a>(keep: &'a str, dup: &'a str, order: &[String]) -> (&'a str, &'a str) {
    let inside = |id: &str| order.iter().any(|x| x.eq_ignore_ascii_case(id));
    if inside(dup) && !inside(keep) {
        (dup, keep)
    } else {
        (keep, dup)
    }
}

pub fn set_description(id: &str, description: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/set", id, "description", description], store)?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub description: String,
    pub device: String,
    /// `path` 字段（如 `\Windows\system32\winload.efi`），用来识别启动加载器
    pub path: Option<String>,
}

/// 列出全部启动项，带 device 字段，便于过滤出 VHD 项。
pub fn list(store: Option<&Path>) -> Result<Vec<Entry>> {
    ensure_admin()?;
    let text = bcdedit(&["/enum", "/v"], store)?;
    Ok(parse_entries(&text))
}

fn parse_entries(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut cur: Option<Entry> = None;

    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if let Some(e) = cur.take() {
                out.push(e);
            }
            continue;
        }
        let lower = line.to_lowercase();
        let is_id = lower.starts_with("identifier") || line.starts_with("标识符");
        if is_id {
            if let Some(e) = cur.take() {
                out.push(e);
            }
            if let Some(guid) = extract_guid(line) {
                cur = Some(Entry {
                    id: guid,
                    description: String::new(),
                    device: String::new(),
                    path: None,
                });
            }
            continue;
        }
        if let Some(e) = cur.as_mut() {
            let is_desc = lower.starts_with("description") || line.starts_with("描述");
            let is_path = lower.starts_with("path") || line.starts_with("路径");
            if is_desc {
                e.description = take_value(line);
            } else if is_path {
                e.path = Some(take_value(line));
            } else if lower.starts_with("device") || line.starts_with("设备") {
                e.device = take_value(line);
            }
        }
    }
    if let Some(e) = cur.take() {
        out.push(e);
    }
    out.retain(|e| !e.id.is_empty());
    out
}

fn take_value(line: &str) -> String {
    // 形如 `description             Windows 11`，用两个以上空格分隔
    match line.find("  ") {
        Some(_) => {
            let mut it = line.splitn(2, char::is_whitespace);
            let key = it.next().unwrap_or("");
            let rest = line[key.len()..].trim().to_string();
            rest
        }
        None => String::new(),
    }
}

/// 取 `{xxxx-...}` 形式的标识符。
fn extract_guid(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let rest = &text[start..];
    let end = rest.find('}')?;
    if end < 2 {
        return None;
    }
    Some(rest[..=end].to_string())
}

/// BCD 中 VHD 位置写法：`[D:]\path\to\file.vhdx`
fn vhd_location(vhd: &Path) -> Result<String> {
    let root = win::volume_root(vhd)
        .ok_or_else(|| Error::Run("VHD 必须在本地盘符上".to_string()))?;
    let drive = root.trim_end_matches('\\');
    let rest = vhd.to_string_lossy();
    // 去掉盘符前缀，保留 `\dir\file.vhdx`
    let idx = rest.find('\\').unwrap_or(2);
    let tail = &rest[idx..];
    Ok(format!("[{drive}]{tail}"))
}

// ===================== 完整条目读取与智能编辑 =====================
//
// 与 `list()` 的区别：`dump_all` 把每个条目的**全部元素**都解析出来（displayorder、
// inherit、recoverysequence、testsigning 之类），供编辑器逐字段改写。
// bcdedit 的元素名是英文（device/path/description…），只有“标识符”这一个键是本地化的，
// 这里统一归一化成 identifier。

/// 一个启动项的完整信息。
#[derive(Clone, Debug, Default)]
pub struct EntryDetail {
    /// bcdedit 输出的标题行，如 “Windows 启动管理器”
    pub kind: String,
    pub id: String,
    /// 元素按 bcdedit 输出顺序保存，键名统一小写英文
    pub fields: Vec<(String, String)>,
}

impl EntryDetail {
    pub fn get(&self, key: &str) -> Option<&str> {
        let k = key.to_ascii_lowercase();
        self.fields
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(&k))
            .map(|(_, v)| v.as_str())
    }

    pub fn val(&self, key: &str) -> String {
        self.get(key).unwrap_or("").to_string()
    }

    pub fn description(&self) -> String {
        self.val("description")
    }

    /// 列表里显示的名字：有描述用描述，没有就退回标题。
    pub fn title(&self) -> String {
        let d = self.description();
        if d.trim().is_empty() {
            self.kind.clone()
        } else {
            d
        }
    }

    pub fn device(&self) -> String {
        self.val("device")
    }

    pub fn path(&self) -> String {
        self.val("path")
    }

    /// 是否 VHD/VHDX 启动项（device 或 osdevice 是 vhd= 形式）。
    pub fn is_vhd(&self) -> bool {
        self.device().starts_with("vhd=")
            || self.val("osdevice").starts_with("vhd=")
    }

    /// 是否是“启动管理器”这种带 displayorder 的容器项。
    pub fn is_manager(&self) -> bool {
        self.get("displayorder").is_some()
            || self.id.eq_ignore_ascii_case("{bootmgr}")
            || self.id.eq_ignore_ascii_case("{fwbootmgr}")
    }

    /// 是否 UEFI 固件层条目。
    pub fn is_firmware(&self) -> bool {
        self.id.eq_ignore_ascii_case("{fwbootmgr}")
            || self.get("fwbootmgr").is_some()
    }

    /// yes/no 型元素。
    pub fn flag(&self, key: &str) -> bool {
        matches!(
            self.get(key).map(|v| v.trim().to_ascii_lowercase()).as_deref(),
            Some("yes" | "true" | "on" | "1")
        )
    }

    /// 解析 displayorder：`{a} {b} {c}` -> ["{a}","{b}","{c}"]
    pub fn display_order(&self) -> Vec<String> {
        let raw = self.val("displayorder");
        let mut out = Vec::new();
        let mut rest = raw.as_str();
        while let Some(i) = rest.find('{') {
            let tail = &rest[i..];
            if let Some(j) = tail.find('}') {
                out.push(tail[..=j].to_string());
                rest = &tail[j + 1..];
            } else {
                break;
            }
        }
        out
    }

    /// 取 `{x}` 形式的单值元素。
    pub fn guid_of(&self, key: &str) -> Option<String> {
        let v = self.val(key);
        extract_guid(&v)
    }
}

/// 读取“活动启动项”（bcdedit /enum /v），这是日常编辑要用的那一份。
pub fn dump_all(store: Option<&Path>) -> Result<Vec<EntryDetail>> {
    ensure_admin()?;
    let text = bcdedit(&["/enum", "/v"], store)?;
    Ok(parse_details(&text))
}

/// 连继承对象一起读（`/enum all /v`），排障时才需要。
pub fn dump_everything(store: Option<&Path>) -> Result<Vec<EntryDetail>> {
    ensure_admin()?;
    let text = bcdedit(&["/enum", "all", "/v"], store)?;
    let mut v = parse_details(&text);
    normalize_aliases(&mut v, store);
    Ok(v)
}

/// 在条目集合里找与 `cur` 同一条（`device` + `path` 都相同）的那条 —— 用来把
/// `{current}` 别名换回真实 GUID（0.6.44）。
///
/// 只认 `标识符` 是真 GUID 的条目：`/enum all /v` 里那条正在运行的对象**自己就可能
/// 以 `{current}` 出现**，不过滤就会“把 `{current}` 换成 `{current}`”白忙一场
/// （0.6.45）。`device` / `path` 任一为空也不认，避免乱配。
fn match_by_device_path(entries: &[EntryDetail], cur: &EntryDetail) -> Option<String> {
    let dv = cur.val("device").trim().to_lowercase();
    let pa = cur.val("path").trim().to_lowercase();
    if dv.is_empty() || pa.is_empty() {
        return None;
    }
    entries
        .iter()
        .find(|e| {
            is_guid(&e.id)
                && e.val("device").trim().to_lowercase() == dv
                && e.val("path").trim().to_lowercase() == pa
        })
        .map(|e| e.id.clone())
}

/// 把 `displayorder` / `default` 里的别名（`{current}` / `{default}`）换成真实 GUID。
///
/// `/enum all /v` 会把“指向正在运行那条”的元素打成 `{current}`，而对象自己的
/// `标识符` 是真 GUID；直接比字符串就会把那条判成“不在菜单里”，折叠视图里
/// C: 的系统条目整个消失（2026-12-21 15:36 现场）。
///
/// 解析顺序：① `{bootmgr}` 的 `default` 本身是真 GUID 就用它；② 否则跑一次
/// `bcdedit /enum {current} /v` 拿到“当前条目”的元素特征（`device` + `path`），
/// 在全量条目里回查同一条 —— 这样不依赖 bcdedit 打不打印别名。
fn normalize_aliases(entries: &mut Vec<EntryDetail>, store: Option<&Path>) {
    let Some(mi) = entries
        .iter()
        .position(|e| e.is_manager() && !e.is_firmware())
    else {
        return;
    };
    let has_alias = entries[mi].fields.iter().any(|(k, v)| {
        (k == "displayorder" || k == "default")
            && (v.contains("{current}") || v.contains("{default}"))
    });
    if !has_alias {
        return;
    }

    let mut real = entries[mi].guid_of("default").filter(|g| is_guid(g));
    if real.is_none() {
        if let Ok(text) = bcdedit(&["/enum", "{current}", "/v"], store) {
            if let Some(cur) = parse_details(&text).into_iter().next() {
                real = match_by_device_path(entries, &cur);
            }
        }
    }
    let Some(real) = real else { return };
    // 换出来的 id 必须是真存在的一条，否则宁可不换
    if !entries.iter().any(|e| e.id.eq_ignore_ascii_case(&real)) {
        return;
    }

    for (k, v) in entries[mi].fields.iter_mut() {
        if k == "displayorder" || k == "default" {
            let swapped: Vec<String> = v
                .split_whitespace()
                .map(|t| {
                    if t.eq_ignore_ascii_case("{current}") || t.eq_ignore_ascii_case("{default}") {
                        real.clone()
                    } else {
                        t.to_string()
                    }
                })
                .collect();
            *v = swapped.join(" ");
        }
    }

    // 有条目自己的标识符就是别名的（有的 bcdedit 会这么打）：
    // - 若同一条对象已经以真 GUID 出现过 → 这个别名块是**重复行**，丢掉，别让列表多一行；
    // - 若真 GUID 那条不在本次枚举里 → 把别名块改名成真 GUID。
    let real_exists = entries
        .iter()
        .any(|e| e.id.eq_ignore_ascii_case(&real) && !e.is_manager());
    if real_exists {
        entries.retain(|e| {
            !(e.id.eq_ignore_ascii_case("{current}") || e.id.eq_ignore_ascii_case("{default}"))
        });
    } else {
        for e in entries.iter_mut() {
            if e.id.eq_ignore_ascii_case("{current}") || e.id.eq_ignore_ascii_case("{default}") {
                e.id = real.clone();
                for (k, v) in e.fields.iter_mut() {
                    if k == "identifier" {
                        *v = real.clone();
                    }
                }
            }
        }
    }
}

/// UEFI 固件启动序列（`bcdedit /enum firmware /v`）。
pub fn dump_firmware() -> Result<Vec<EntryDetail>> {
    ensure_admin()?;
    let text = bcdedit(&["/enum", "firmware", "/v"], None)?;
    Ok(parse_details(&text))
}

fn is_dash_line(t: &str) -> bool {
    let t = t.trim();
    t.len() >= 8 && t.chars().all(|c| c == '-')
}

fn norm_key(k: &str) -> String {
    match k {
        "标识符" => "identifier".to_string(),
        "描述" => "description".to_string(),
        "设备" => "device".to_string(),
        "路径" => "path".to_string(),
        _ => k.to_ascii_lowercase(),
    }
}

/// 解析 `bcdedit /enum [/all] /v` 的文本输出。
fn parse_details(text: &str) -> Vec<EntryDetail> {
    let mut out: Vec<EntryDetail> = Vec::new();
    let mut pending_title = String::new();
    let mut cur: Option<EntryDetail> = None;

    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if is_dash_line(line) {
            continue;
        }
        let lower = line.to_lowercase();
        let is_id = lower.starts_with("identifier") || line.trim_start().starts_with("标识符");

        if is_id {
            if let Some(e) = cur.take() {
                out.push(e);
            }
            let id = extract_guid(line).unwrap_or_default();
            let mut e = EntryDetail {
                kind: pending_title.clone(),
                id: id.clone(),
                fields: Vec::new(),
            };
            e.fields.push(("identifier".to_string(), id));
            cur = Some(e);
            continue;
        }

        let trimmed = line.trim_start();
        // 元素行：键在第一列（无缩进）；续行是缩进后的 {guid}
        let indented = line.len() != trimmed.len();
        if let Some(e) = cur.as_mut() {
            if indented && trimmed.starts_with('{') {
                if let Some(last) = e.fields.last_mut() {
                    if last.0 == "displayorder" || last.0 == "toolsdisplayorder" {
                        last.1.push(' ');
                        last.1.push_str(trimmed);
                        continue;
                    }
                }
            }
            let mut it = trimmed.splitn(2, char::is_whitespace);
            let key = it.next().unwrap_or("");
            let rest = trimmed[key.len()..].trim().to_string();
            let key = norm_key(key);
            if key.is_empty() {
                continue;
            }
            if key == "displayorder" || key == "toolsdisplayorder" {
                // 可能已经有一行，追加
                if let Some(last) = e.fields.last_mut() {
                    if last.0 == key {
                        last.1.push(' ');
                        last.1.push_str(&rest);
                        continue;
                    }
                }
            }
            e.fields.push((key, rest));
        } else {
            // 条目标题行
            pending_title = trimmed.to_string();
        }
    }
    if let Some(e) = cur.take() {
        out.push(e);
    }
    out.retain(|e| !e.id.is_empty());
    out
}

/// 写一个元素。`value` 为空等价于删除该元素（bcdedit 不接受空值）。
pub fn set_element(id: &str, key: &str, value: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    let v = value.trim();
    if v.is_empty() {
        return delete_element(id, key, store);
    }
    // device / osdevice 里的 `,locate=custom:N` 不在界面上暴露、也不该由用户或旧数据
    // 带进来：bcdedit 自己会按元素类型补正确的限定符。把旧值原样回写就是把错误定位符
    // 固化下去（`locate=custom:1` 这类条目正是这么来的），所以写之前先摘掉。
    let v = if key == "device" || key == "osdevice" {
        strip_locate(v)
    } else {
        v.to_string()
    };
    bcdedit(&["/set", id, key, &v], store)?;
    Ok(())
}

/// 摘掉 `vhd=[D:]\x.vhdx,locate=custom:N` 尾巴上的定位限定符。
///
/// 只裁“最后一段且全是数字”的情况，别动路径里其它内容。
pub fn strip_locate(value: &str) -> String {
    let v = value.trim();
    let lower = v.to_lowercase();
    if let Some(pos) = lower.rfind(",locate=custom:") {
        let tail = &v[pos + ",locate=custom:".len()..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return v[..pos].trim_end().to_string();
        }
    }
    v.to_string()
}

/// 删掉一个元素。
pub fn delete_element(id: &str, key: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/deletevalue", id, key], store)?;
    Ok(())
}

/// 设置 yes/no 型开关。
pub fn set_flag(id: &str, key: &str, on: bool, store: Option<&Path>) -> Result<()> {
    set_element(id, key, if on { "yes" } else { "no" }, store)
}

/// `{current}` / `{default}` 这类别名。
///
/// `bcdedit /enum /v` 会把别名解析成真实 GUID 打出来（`{current}` 变成正在运行的那条），
/// 拿别名去和 displayorder 里的 GUID 比字符串永远对不上。这种时候一律按“已在菜单里”
/// 处理：宁可漏报，也不能因为比对不上就去重写用户的 displayorder（实测真机上
/// `/set {bootmgr} displayorder {current} /addlast` 会把 {current} 从第一位移到末尾）。
fn is_bcd_alias(id: &str) -> bool {
    let t = id
        .trim()
        .trim_matches(|c| c == '{' || c == '}')
        .to_ascii_lowercase();
    matches!(
        t.as_str(),
        "current" | "default" | "bootmgr" | "fwbootmgr" | "memdiag" | "globalsettings"
    )
}

/// 这条启动项在不在启动菜单里（`{bootmgr}` 的 displayorder）。
///
/// 为什么单独判：BCD 数据库里的条目和启动菜单里能看到的条目是两回事。`list()` 走
/// `bcdedit /enum /v`，读的是**全部**条目；某条 GUID 存在、界面上也有，但 displayorder
/// 里没有它，开机菜单就不会出现，`default` 指过去也没意义（bootmgr 按菜单第一项启动）。
pub fn in_display_order(id: &str, store: Option<&Path>) -> Result<bool> {
    let entries = dump_all(store)?;
    let Some(mgr) = boot_manager(&entries) else {
        return Ok(false);
    };
    // 别名互认：displayorder 里可能写着 `{current}`，而要比的是真实 GUID。
    // 0.6.38：真实 GUID 从 `default` 元素取，不再用 `resumeobject`（现场它指向 VHDX 条目）。
    let real = real_current(mgr);
    if resolve_aliases(&mgr.display_order(), real.as_deref())
        .iter()
        .any(|x| x.eq_ignore_ascii_case(id))
    {
        return Ok(true);
    }
    Ok(is_bcd_alias(id))
}

/// Windows 启动管理器对象的规范 GUID（`/enum /v` 打印这个，`/enum {bootmgr}` 打印别名）。
pub const BOOTMGR_ID: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";

/// 从条目集合里挑出**真正的** Windows 启动管理器。
///
/// 不能只看 `displayorder` 就当成启动管理器：UEFI 固件项（`{fwbootmgr}`）、甚至
/// NV Unlock 这类 EFI 应用对象自己也可能带 displayorder 元素，随手取第一条会把
/// 菜单顺序判到错的容器上（真机上就因此误报过“不在启动菜单”）。
pub fn boot_manager(entries: &[EntryDetail]) -> Option<&EntryDetail> {
    entries
        .iter()
        .find(|e| e.id.eq_ignore_ascii_case(BOOTMGR_ID) || e.id.eq_ignore_ascii_case("{bootmgr}"))
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.is_manager() && !e.is_firmware() && !e.id.contains("a5a30fa2"))
        })
}

/// 把一条启动项追加到 `{bootmgr}` 的 displayorder 末尾（已在里面就别重复加）。
pub fn append_display_order(id: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/set", "{bootmgr}", "displayorder", id, "/addlast"], store)?;
    Ok(())
}

/// 设默认启动项（`{bootmgr}` 的 default 元素）。
///
/// 默认项必须在菜单里，否则 bootmgr 找不到它、直接按菜单第一项启动 —— 用户看到的是
/// “设了默认却进了原来那个系统”，而且没有任何报错。所以先补进 displayorder 再设。
pub fn set_default(id: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    if !is_bcd_alias(id) {
        // bcdedit 本身不校验：给一个已经删掉的 GUID 设默认它照样“成功”，
        // 还会把那个空 GUID 塞进 displayorder，菜单里从此多一条指向空气的项。
        // 用 /enum all：菜单外残留的项也可能被设默认（下面会先把它补进 displayorder）。
        let entries = dump_everything(store)?;
        let Some(e) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(id)) else {
            return Err(Error::Run(format!(
                "找不到启动项 {id}（可能已经被删掉了），请刷新列表后再选"
            )));
        };
        // 父盘不许设默认：菜单里混进父盘项还能靠肉眼躲开，设成默认就是每次开机都写父盘
        if let Some(vhd) = vhd_path_of(&e.val("device")) {
            if vhd.is_file() {
                if let Some(c) = parent_of_some_child(&vhd) {
                    return Err(Error::Run(format!(
                        "不能把父盘设为默认启动：{} 已经差分出了子盘 {}，启动进父盘会往里写内容，\
                         子盘立刻失效。要进这套系统，请用子盘自己的引导项",
                        vhd.display(),
                        c.display()
                    )));
                }
            }
        }
    }
    // 0.6.38：走归并去重 + 整表写回，别用 `/addlast`（现场证明它会把 `{current}` 挪位、
    // 判重错了还会多出一条）。
    ensure_in_display_order(id, store)?;
    bcdedit(&["/set", "{bootmgr}", "default", id], store)?;
    Ok(())
}

/// 设启动菜单超时秒数。
pub fn set_timeout(secs: u32, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    let s = secs.to_string();
    bcdedit(&["/set", "{bootmgr}", "timeout", &s], store)?;
    Ok(())
}

/// 显示/隐藏启动菜单（`displaybootmenu`）。
pub fn set_display_menu(show: bool, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(
        &[
            "/set",
            "{bootmgr}",
            "displaybootmenu",
            if show { "yes" } else { "no" },
        ],
        store,
    )?;
    Ok(())
}

/// 重写启动菜单顺序（`{bootmgr}` 的 displayorder 列表）。
pub fn set_display_order(ids: &[String], store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    if ids.is_empty() {
        return Err(Error::Run("显示顺序不能为空".to_string()));
    }
    let mut args: Vec<&str> = vec!["/set", "{bootmgr}", "displayorder"];
    for id in ids {
        args.push(id.as_str());
    }
    bcdedit(&args, store)?;
    Ok(())
}

/// 删除一个启动项（带 /f，否则会追问是否删除）。
pub fn delete_entry(id: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/delete", id, "/f"], store)?;
    Ok(())
}

// -------- 操作日志：做了什么 + 实质变化了什么 --------

/// BCD 的“菜单面”快照：默认项、启动菜单顺序、全部条目标识符。
///
/// 只记这三样：它们是用户真正能感知的实质变化。bcdedit 的原始输出不往日志里灌。
#[derive(Default, Clone)]
struct BcdSnap {
    default: Option<String>,
    order: Vec<String>,
    ids: Vec<String>,
}

impl BcdSnap {
    fn take(store: Option<&Path>) -> Self {
        let mut s = BcdSnap::default();
        if let Ok(entries) = dump_everything(store) {
            s.ids = entries.iter().map(|e| e.id.to_lowercase()).collect();
            if let Some(mgr) = boot_manager(&entries) {
                s.default = Some(mgr.val("default"));
                s.order = mgr.display_order();
            }
        }
        s
    }
}

fn describe_change(before: &BcdSnap, after: &BcdSnap) -> String {
    let mut parts: Vec<String> = Vec::new();
    if before.order.len() != after.order.len()
        || before
            .order
            .iter()
            .zip(after.order.iter())
            .any(|(a, b)| !a.eq_ignore_ascii_case(b))
    {
        let added: Vec<String> = after
            .order
            .iter()
            .filter(|i| !before.order.iter().any(|b| b.eq_ignore_ascii_case(i)))
            .cloned()
            .collect();
        let removed: Vec<String> = before
            .order
            .iter()
            .filter(|i| !after.order.iter().any(|a| a.eq_ignore_ascii_case(i)))
            .cloned()
            .collect();
        let mut t = format!("启动菜单 {}→{} 项", before.order.len(), after.order.len());
        if !added.is_empty() {
            t.push_str(&format!("，新增 {}", added.join(" ")));
        }
        if !removed.is_empty() {
            t.push_str(&format!("，移除 {}", removed.join(" ")));
        }
        parts.push(t);
    }
    let d0 = before.default.as_deref().map(|s| s.to_lowercase());
    let d1 = after.default.as_deref().map(|s| s.to_lowercase());
    if d0 != d1 {
        parts.push(format!(
            "默认项 {}→{}",
            before.default.as_deref().unwrap_or("无"),
            after.default.as_deref().unwrap_or("无")
        ));
    }
    if before.ids.len() != after.ids.len() {
        parts.push(format!("BCD 条目 {}→{} 条", before.ids.len(), after.ids.len()));
    }
    if parts.is_empty() {
        "无变化（结果与操作前一致）".to_string()
    } else {
        parts.join("；")
    }
}

/// 包住一次 BCD 改动，往日志里补“操作”“变化”两行。
///
/// 口径按用户要求：只交代做了什么、实质变化是什么（菜单项数、默认项、条目数），
/// 不做逐条命令回放；失败时也记一行，说明“没改动”。
pub fn with_change_log<F, T>(
    store: Option<&Path>,
    log: &mut Vec<String>,
    op: &str,
    f: F,
) -> Result<T>
where
    F: FnOnce() -> Result<T>,
{
    let before = BcdSnap::take(store);
    log.push(format!("[操作] {op}"));
    let r = f();
    let after = BcdSnap::take(store);
    match &r {
        Ok(_) => log.push(format!("[变化] {}", describe_change(&before, &after))),
        Err(e) => log.push(format!("[变化] 未生效：{e}")),
    }
    r
}

// -------- UEFI 固件启动序列 --------

/// 改固件启动顺序（`{fwbootmgr}` 的 displayorder）。
pub fn fw_set_order(ids: &[String]) -> Result<()> {
    ensure_admin()?;
    if ids.is_empty() {
        return Err(Error::Run("固件启动顺序不能为空".to_string()));
    }
    let mut args: Vec<&str> = vec!["/set", "{fwbootmgr}", "displayorder"];
    for id in ids {
        args.push(id.as_str());
    }
    bcdedit(&args, None)?;
    Ok(())
}

/// 指定“下一次启动该项”（`{fwbootmgr}` 的 bootsequence）。
pub fn fw_set_next(id: &str) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/set", "{fwbootmgr}", "bootsequence", id], None)?;
    Ok(())
}

/// 删除固件启动项。
pub fn fw_delete(id: &str) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/delete", id, "/f"], None)?;
    Ok(())
}

/// 从一批条目里挑出 displayorder 列出的顺序，用于列表排序。
///
/// 只把“启动管理器本身”排除在外：别的对象（EFI 应用、固件项）虽然偶尔自带
/// displayorder 元素，它们照样是能在菜单里选中的启动项，不能一起丢掉。
/// 启动菜单里的条目：按 `displayorder` 取，别名换成真实 GUID，只留确实存在的。
///
/// 0.6.43：GUI/CLI 的数据源改成 `/enum all`（`/enum /v` 在 2026-12-21 现场没把
/// “正在运行的那条”列出来 —— 关掉「全部对象」后 C: 的 1809 直接消失），
/// 于是“菜单里有哪些”必须自己按 displayorder 算，不能再靠 `/enum` 的输出范围。
pub fn menu_ids(entries: &[EntryDetail]) -> Vec<String> {
    menu_ids_checked(entries).0
}

/// 菜单项 + “解析不了的 displayorder 元素个数”。
///
/// 第二个值不为 0 说明 `displayorder` 里有指向不到任何条目的元素（`{current}` 这类别名
/// 在极端情况下仍可能留下来）。此时**不能**拿菜单列表去覆盖 displayorder，否则那条会
/// 被真的从启动菜单里抹掉；界面要退回“全量显示 + 提示”（0.6.45）。
pub fn menu_ids_checked(entries: &[EntryDetail]) -> (Vec<String>, usize) {
    let Some(mgr) = boot_manager(entries) else {
        return (Vec::new(), 0);
    };
    let raw = mgr.display_order();
    let resolved = resolve_aliases(&raw, real_current(mgr).as_deref());
    let mut ids: Vec<String> = Vec::new();
    let mut unresolved = 0usize;
    for id in resolved {
        if entries.iter().any(|e| e.id.eq_ignore_ascii_case(&id)) {
            if !ids.iter().any(|x: &String| x.eq_ignore_ascii_case(&id)) {
                ids.push(id);
            }
        } else {
            unresolved += 1;
        }
    }
    (ids, unresolved)
}

/// 启动管理器层面的悬空引用：`{bootmgr}` 的 `resumeobject` 指向一个**不存在**的对象时，
/// 返回 `(悬空的 GUID, 可指过去的真实恢复对象)`。
///
/// 第二项是 store 里加载器为 `winresume.*` 的条目（休眠恢复对象），没有就为 `None`。
///
/// 2026-12-21 现场：那台机的 `resumeobject` = `50d55f5a`，而 store 里早就没有这个对象了
/// （它当年是 C: 的启动项本体，被 `50d55f5b` 顶替后留下的死引用）。0.6.37 及更早的代码
/// 把 `resumeobject` 当菜单项来源，于是这个死引用还被写进了 `displayorder`。
pub fn dangling_resume_object(entries: &[EntryDetail]) -> Option<(String, Option<String>)> {
    let mgr = boot_manager(entries)?;
    let id = mgr.guid_of("resumeobject")?;
    if id.is_empty() || !is_guid(&id) {
        return None;
    }
    if entries.iter().any(|e| e.id.eq_ignore_ascii_case(&id)) {
        return None;
    }
    let want = entries
        .iter()
        .find(|e| e.val("path").to_lowercase().contains("winresume"))
        .map(|e| e.id.clone());
    Some((id, want))
}

/// 把 `{bootmgr}` 的 `resumeobject` 指到给定对象（只改这一个元素，不动 displayorder/default）。
pub fn set_resume_object(id: &str, store: Option<&Path>) -> Result<()> {
    ensure_admin()?;
    bcdedit(&["/set", "{bootmgr}", "resumeobject", id], store)?;
    Ok(())
}

/// 重写 `displayorder` 的计划：`(要写回的菜单项, 被剔除的失效元素)`。
///
/// 2026-12-21 16:31 现场：`default` 指向 `50d55f5b`，而 `displayorder` 里是
/// `50d55f5a`（该对象已不存在）+ 两条 VHDX —— 结果**开机菜单里看不到系统条目本身**，
/// 工具列表也跟着少一条。修法就是“只写确实存在的条目”，可选把某条补到末尾。
pub fn menu_repair_plan(
    entries: &[EntryDetail],
    append: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let mut ids: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    if let Some(mgr) = boot_manager(entries) {
        for t in mgr.display_order() {
            if entries.iter().any(|e| e.id.eq_ignore_ascii_case(&t)) {
                if !ids.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                    ids.push(t);
                }
            } else {
                dropped.push(t);
            }
        }
    }
    if let Some(a) = append {
        if entries.iter().any(|e| e.id.eq_ignore_ascii_case(a))
            && !ids.iter().any(|x| x.eq_ignore_ascii_case(a))
        {
            ids.push(a.to_string());
        }
    }
    (ids, dropped)
}

/// 列表视图：`show_all=false` 只给菜单里的（按菜单顺序），`true` 给全部条目（菜单在前）。
pub fn view_ids(entries: &[EntryDetail], menu: &[String], show_all: bool) -> Vec<String> {
    if show_all || menu.is_empty() {
        ordered_ids(boot_manager(entries), entries)
    } else {
        menu.to_vec()
    }
}

pub fn ordered_ids(manager: Option<&EntryDetail>, entries: &[EntryDetail]) -> Vec<String> {
    let skip = boot_manager(entries).map(|m| m.id.clone());
    let is_container = |e: &EntryDetail| match &skip {
        Some(id) => e.id.eq_ignore_ascii_case(id),
        None => e.is_manager(),
    };
    match manager {
        Some(m) => {
            let order = m.display_order();
            let mut out: Vec<String> = Vec::new();
            for id in order {
                if entries.iter().any(|e| e.id.eq_ignore_ascii_case(&id)) {
                    out.push(id);
                }
            }
            for e in entries {
                if !is_container(e) && !out.iter().any(|x| x.eq_ignore_ascii_case(&e.id)) {
                    out.push(e.id.clone());
                }
            }
            out
        }
        None => entries
            .iter()
            .filter(|e| !is_container(e))
            .map(|e| e.id.clone())
            .collect(),
    }
}

// ===================== 引导扫描与自动修复 =====================
//
// 修复本身不复杂：`bcdboot <Windows目录> /s <ESP> /f UEFI|BIOS /l zh-cn`
// 就是微软官方的“重建引导文件 + 重建 BCD”标准动作。真正费事的是**判断该修谁**：
// 扫描出所有带 \Windows\System32\ntoskrnl.exe 的卷、读出系统版本区分 Win10/Win11、
// 找到可用的 ESP（FAT32 且带 \EFI\Microsoft\Boot），然后按固件类型选 /f 参数。

/// 扫描到的一套 Windows 安装。
#[derive(Clone, Debug)]
pub struct WinInstall {
    pub letter: char,
    /// `10.0.26100.1742` 这种内核版本
    pub version: String,
    /// 有 winload.efi -> 可按 UEFI 引导
    pub efi: bool,
    /// 有 winload.exe -> 可按 BIOS 引导
    pub bios: bool,
}

impl WinInstall {
    /// 按内核 build 判断是 Win10 还是 Win11（22000 起为 Win11）。
    pub fn family(&self) -> &'static str {
        family_of(&self.version)
    }
}

/// 只按 build 判版本。
///
/// 不能用注册表 ProductName：Windows 11 的 `ProductName` 至今仍写 "Windows 10"，
/// 本机 R7000 甚至写 "Windows 10 IoT Enterprise" 而 build 是 28000。
pub fn family_of(version: &str) -> &'static str {
    let build: u32 = version
        .split('.')
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if build >= 22000 {
        "Windows 11"
    } else if build >= 10240 {
        "Windows 10"
    } else if build > 0 {
        "Windows（旧版）"
    } else {
        "Windows（版本未知）"
    }
}

/// BCD 条目的 `device` / `osdevice` 值对应的卷根。
///
/// * `partition=C:` -> `C:\`
/// * `vhd=[C:]\vhd\a.vhdx` -> None（VHD 没挂载就没法读里面的 ntoskrnl）
/// * `\Device\HarddiskVolume3` -> None
pub fn device_volume(dev: &str) -> Option<String> {
    let d = dev.trim();
    let d = d.strip_prefix("partition=").unwrap_or(d);
    let d = d.strip_prefix("volume=").unwrap_or(d);
    let mut chars = d.chars();
    match (chars.next(), chars.next()) {
        (Some(c), Some(':')) if c.is_ascii_alphabetic() => {
            Some(format!("{}:\\", c.to_ascii_uppercase()))
        }
        _ => None,
    }
}

/// 某个 BCD 条目的系统盘实测版本。
#[derive(Clone, Debug)]
pub enum VersionProbe {
    /// 读到了内核版本
    Known(String),
    /// 条目在 VHD 里，需要先挂载才能读
    NeedMount,
    /// 拿不到（分区没挂载 / 没权限 / 不认识的形式）
    Unknown,
}

impl VersionProbe {
    pub fn text(&self) -> String {
        match self {
            VersionProbe::Known(v) => format!("{}（{v}）", family_of(v)),
            VersionProbe::NeedMount => "需挂载后检测".to_string(),
            VersionProbe::Unknown => "未检测".to_string(),
        }
    }
}

/// 读条目 device/osdevice 指向的卷里的 ntoskrnl.exe 版本。
pub fn probe_version(device: &str, osdevice: &str) -> VersionProbe {
    let mut need_mount = false;
    for dev in [device, osdevice] {
        if dev.trim().starts_with("vhd=") {
            need_mount = true;
            continue;
        }
        if let Some(root) = device_volume(dev) {
            let ntos = PathBuf::from(format!("{root}Windows\\System32\\ntoskrnl.exe"));
            if ntos.is_file() {
                if let Some(v) = win::file_version(&ntos) {
                    return VersionProbe::Known(v);
                }
            }
        }
    }
    if need_mount {
        VersionProbe::NeedMount
    } else {
        VersionProbe::Unknown
    }
}

/// 扫描到的 ESP / 系统分区。
///
/// ESP 是 GPT 磁盘上类型 GUID 为 `c12a7328-f81f-11d2-ba4b-00a0c93ec93b` 的 FAT 分区，
/// **正常没有盘符**，所以必须靠卷 GUID 枚举才能看见它，靠 A:-Z: 遍历永远是 0 个。
#[derive(Clone, Debug)]
pub struct EspInfo {
    /// `\\?\Volume{...}\`
    pub volume: String,
    /// 已经挂了盘符时才有
    pub letter: Option<char>,
    pub fs: String,
    pub has_bcd: bool,
    /// 分区表是 GPT
    pub gpt: bool,
    /// GPT 分区类型 GUID（小写，带连字符）
    pub type_guid: String,
    pub partition_number: u32,
    /// 物理磁盘号，未知时为 u32::MAX
    pub disk_number: u32,
}

impl EspInfo {
    /// 卷根路径，用来拼 `\EFI\Microsoft\Boot\BCD`。
    pub fn root(&self) -> &str {
        &self.volume
    }

    /// GPT 类型 GUID 确实是 EFI 系统分区。
    pub fn is_esp_type(&self) -> bool {
        self.type_guid.eq_ignore_ascii_case(win::GPT_ESP)
    }

    /// 列表里显示的名字：有盘符报盘符，没有就写“无盘符”。
    pub fn label(&self) -> String {
        match self.letter {
            Some(c) => format!("{c}:（已有盘符）"),
            None => "无盘符（修复时自动挂载）".to_string(),
        }
    }

    /// 位置描述，例如 `磁盘 0 分区 3 · FAT32 · GPT/ESP`。
    pub fn position(&self) -> String {
        let mut s = String::new();
        if self.disk_number != u32::MAX {
            s.push_str(&format!("磁盘 {} 分区 {}", self.disk_number, self.partition_number));
        } else if self.partition_number > 0 {
            s.push_str(&format!("分区 #{}", self.partition_number));
        } else {
            s.push_str("位置未知");
        }
        s.push_str(&format!(" · {}", self.fs));
        if self.gpt {
            s.push_str(if self.is_esp_type() {
                " · GPT/ESP"
            } else {
                " · GPT(非 ESP 类型)"
            });
        }
        s
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub windows: Vec<WinInstall>,
    pub esps: Vec<EspInfo>,
    /// 当前固件是不是 UEFI
    pub uefi: bool,
    /// 扫描时顺带体检出来的无效 VHD 启动项（文件找不到、加载器不匹配等）。
    /// 用户点「引导修复」就是为了把不能启动的东西揪出来，光看“有几个 Windows、
    /// 有几个 ESP”不够——指向已删文件的鬼条目会一直躺在启动菜单里等着被选中。
    pub bad_entries: Vec<HealthItem>,
    /// 跑在 PE 里时被跳过的 PE 自身系统盘（通常是 X: 内存盘）。
    /// PE 的卷里也有 \Windows\System32\ntoskrnl.exe，不跳过就会被当成一个可装系统的
    /// Windows 安装列出来，用户会以为机器上真有两个系统。
    pub pe_skipped: Option<char>,
}

fn existing_drives() -> Vec<char> {
    let mut out = Vec::new();
    for c in b'A'..=b'Z' {
        let letter = c as char;
        let root = format!("{letter}:\\");
        if Path::new(&root).exists() {
            out.push(letter);
        }
    }
    out
}

/// 扫描本机所有 Windows 安装与可用 ESP。
///
/// ESP 判定三重并用：FAT/FAT32 文件系统 + 卷根存在 `\EFI\Microsoft\Boot\BCD` 或
/// `bootmgfw.efi` + GPT 分区类型 GUID 为 ESP。GPT 类型拿不到（非管理员）时退化成前两条。
pub fn scan() -> ScanReport {
    let mut r = ScanReport {
        uefi: win::is_uefi(),
        ..Default::default()
    };
    // PE 自己的内存盘也在 A:-Z: 里，卷内同样有 ntoskrnl.exe，必须排掉
    let in_pe = win::is_pe();
    let pe_drive = if in_pe { win::system_drive() } else { None };
    for letter in existing_drives() {
        if Some(letter) == pe_drive {
            r.pe_skipped = Some(letter);
            continue;
        }
        let root = format!("{letter}:\\");
        let ntos = PathBuf::from(format!("{root}Windows\\System32\\ntoskrnl.exe"));
        if ntos.is_file() {
            r.windows.push(WinInstall {
                letter,
                version: win::file_version(&ntos).unwrap_or_default(),
                efi: PathBuf::from(format!("{root}Windows\\System32\\winload.efi")).is_file(),
                bios: PathBuf::from(format!("{root}Windows\\System32\\winload.exe")).is_file(),
            });
        }
    }

    for vol in win::volumes() {
        let root = vol.guid.as_str();
        let fat = vol.fs.eq_ignore_ascii_case("fat32") || vol.fs.eq_ignore_ascii_case("fat");
        if !fat {
            continue;
        }
        let bcd = PathBuf::from(format!("{root}EFI\\Microsoft\\Boot\\BCD"));
        let loader = PathBuf::from(format!("{root}EFI\\Microsoft\\Boot\\bootmgfw.efi"));
        let has_bcd = bcd.is_file();
        if !has_bcd && !loader.is_file() {
            continue;
        }
        let part = win::partition_info(root);
        let (gpt, type_guid, part_no, disk_no) = match part {
            Some(p) => (p.gpt, p.type_guid.clone(), p.partition_number, p.disk_number),
            None => (false, String::new(), 0, u32::MAX),
        };
        // 分区表是 GPT、类型 GUID 可读、却不是 ESP 类型 -> 这是普通 FAT 数据盘，跳过
        if gpt && !type_guid.is_empty() && !type_guid.eq_ignore_ascii_case(win::GPT_ESP) {
            continue;
        }
        r.esps.push(EspInfo {
            volume: root.to_string(),
            letter: vol.letters.first().copied(),
            fs: vol.fs.clone(),
            has_bcd,
            gpt,
            type_guid,
            partition_number: part_no,
            disk_number: disk_no,
        });
    }
    // 顺带把已有 VHD 启动项体检一遍：扫描的目的就是找出“修不回来的东西”，
    // 指向已删文件、加载器与固件不匹配的条目必须一起报出来。
    // 非管理员读不到 BCD（bcdedit 会直接拒绝），这时保持空列表、不算扫描失败。
    if let Ok(items) = health_check(None) {
        r.bad_entries = items
            .into_iter()
            .filter(|i| !i.problems.is_empty())
            .collect();
    }
    r
}

/// 拼 bcdboot 命令行。
///
/// 关键点：`/f` **必须**和 `/s` 一起用（bcdboot 帮助里写明“与 /s 命令一起使用”）。
/// 只给 `/f BIOS` 不指定分区时，bcdboot 会直接把帮助打印出来并以失败退出 —— 2026-12-17
/// PE 里 BIOS + 未指定系统分区就是这么挂的（日志里那一大段帮助就是它）。
fn bcdboot_args(win_dir: &str, target: Option<char>, uefi: bool) -> Vec<String> {
    let mut a = vec![win_dir.to_string()];
    if let Some(t) = target {
        a.push("/s".into());
        a.push(format!("{t}:"));
        a.push("/f".into());
        a.push(if uefi { "UEFI" } else { "BIOS" }.to_string());
    }
    a.push("/l".into());
    a.push("zh-cn".into());
    a
}

/// 用 bcdboot 重建指定系统的引导文件与 BCD。
///
/// * `target`：UEFI 时是 ESP 盘符；BIOS 时可给系统盘盘符，也可以给 `None`（写活动分区）。
///
/// 0.6.36：BIOS + `target=None` 时先自己判一次“能不能定下来”。0.6.35 虚拟机 PE 现场
/// （C 盘引导被删空后修）日志是：bcdboot 成功 → `[警告] 未指定目标分区，已跳过引导扇区
/// 修复` → 再补一条“已写入当前系统分区 C:”。功能上没坏（系统确实起来了），但一句话把
/// “成功”说成了“跳过”，而且 bcdboot 没带 `/s` 时上层拿不到 store 路径，后面批量加菜单
/// 全走“无 /store”的默认存储，正是标识符重复那个坑的温床。
/// 现在：只有一个 Windows 分区、没有 ESP 时，直接把目标定成该分区，`/s`、`bootsect`、
/// 存储路径、日志口径全部落实；多系统/多分区才继续要求用户手选。
pub fn repair_boot(
    win_letter: char,
    target: Option<char>,
    uefi: bool,
    log: &mut Vec<String>,
) -> Result<()> {
    ensure_admin()?;
    let win_dir = format!("{win_letter}:\\Windows");
    if !Path::new(&win_dir).is_dir() {
        return Err(Error::Run(format!("{win_dir} 不存在")));
    }

    let mut target = target;
    if !uefi {
        // 0.6.39：界面常常已经把目标分区自动填好了，于是走的是“已指定”这条路，
        // 日志里看不到 [自动]。这里补一句判定依据，让日志能自证是怎么定的。
        let auto = if target.is_none() {
            let s = scan();
            if s.windows.len() == 1 && s.esps.is_empty() && s.windows[0].letter == win_letter {
                Some(win_letter)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(t) = auto {
            target = Some(t);
            log.push(format!(
                "[自动] 只找到 1 套 Windows（{win_letter}:）、0 个 ESP，目标分区就按 {win_letter}: 处理\
                 （BIOS/MBR 单盘安装的常规布局）"
            ));
        } else if let Some(t) = target {
            let s = scan();
            if s.windows.len() == 1 && s.esps.is_empty() && s.windows[0].letter == t {
                log.push(format!(
                    "[自动] 已选目标分区 {t}:，与自动判定一致（1 套 Windows、0 个 ESP，BIOS/MBR）"
                ));
            }
        } else {
            let s = scan();
            log.push(format!(
                "[提示] 找到 {} 套 Windows、{} 个 ESP，无法自动判定目标分区，\
                 这次按 bcdboot 默认活动分区处理；要写引导扇区请在上方选“系统分区（活动分区）”",
                s.windows.len(),
                s.esps.len()
            ));
        }
    }

    // 目标存储的路径先算出来：既用于前后快照，也用于校验
    let store_path: Option<PathBuf> = target.map(|t| {
        if uefi {
            PathBuf::from(format!("{t}:\\EFI\\Microsoft\\Boot\\BCD"))
        } else {
            PathBuf::from(format!("{t}:\\Boot\\BCD"))
        }
    });
    let snap_before = BcdSnap::take(store_path.as_deref());
    log.push(format!(
        "[操作] bcdboot 重建 {win_dir} 的 {} 引导（{}）",
        if uefi { "UEFI" } else { "BIOS" },
        target.map_or_else(|| "目标：当前系统分区".to_string(), |t| format!("目标分区 {t}:"))
    ));

    let args = bcdboot_args(&win_dir, target, uefi);
    log.push(format!("[执行] bcdboot.exe {}", args.join(" ")));

    let out = Command::new(win::resolve_command("bcdboot.exe"))
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| Error::Tool(format!("无法执行 bcdboot.exe：{e}")))?;
    let text = win::oem_to_string(&out.stdout) + &win::oem_to_string(&out.stderr);
    for line in text.lines() {
        let t = line.trim();
        if !t.is_empty() {
            log.push(t.to_string());
        }
    }
    if !out.status.success() {
        let code = out
            .status
            .code()
            .map_or_else(|| "未知".to_string(), |c| c.to_string());
        return Err(Error::Tool(format!(
            "bcdboot 执行失败（退出码 {code}）：命令行 bcdboot.exe {}",
            args.join(" ")
        )));
    }

    // BIOS 分支补一步引导扇区：bcdboot /f BIOS 只写 BCD 文件，目标分区的引导扇区
    // 要是指向 ntldr/grub 之类，菜单照样起不来。bootsect 失败只告警（U 盘/移动介质常被拒）。
    if !uefi {
        match target {
            Some(t) => {
                let args = ["/nt60", &format!("{t}:")];
                if run_exe("bootsect.exe", &args).is_ok() {
                    log.push(format!("[BIOS] 已用 bootsect /nt60 {t}: 重写引导扇区"));
                } else {
                    log.push(format!(
                        "[警告] bootsect /nt60 {t}: 失败（介质可能不支持），BCD 已就绪但引导扇区未改动"
                    ));
                }
            }
            None => log.push(
                "[警告] 未指定目标分区，已跳过引导扇区修复；PE 里请在页面上选“系统分区（活动分区）”"
                    .to_string(),
            ),
        }
    }

    // 校验：目标分区上应该出现 BCD
    match target {
        Some(t) => {
            for rel in [r"EFI\Microsoft\Boot\BCD", r"Boot\BCD"] {
                let p = PathBuf::from(format!("{t}:\\{rel}"));
                if p.is_file() {
                    let n = dump_all(Some(&p)).map_or(0, |v| v.len());
                    log.push(format!("{} 已重建，现有 {n} 条启动项", p.display()));
                    break;
                }
            }
        }
        None => {
            // 没指定分区时，至少回报“到底写到了哪个盘”，别让人凭猜
            if let Some((letter, when)) = newest_bcd(uefi) {
                log.push(format!(
                    "未指定目标分区，已写入当前系统分区 {letter}:（{}）",
                    when
                ));
            } else {
                log.push("[警告] 没找到刚写出的 BCD，无法确认写到哪个分区".to_string());
            }
        }
    }
    let snap_after = BcdSnap::take(store_path.as_deref());
    log.push(format!("[变化] {}", describe_change(&snap_before, &snap_after)));
    Ok(())
}

/// 在现有盘符里找最近写入的 BCD，返回（盘符，时间描述）。
fn newest_bcd(uefi: bool) -> Option<(char, String)> {
    let rel = if uefi {
        r"EFI\Microsoft\Boot\BCD"
    } else {
        r"Boot\BCD"
    };
    let mut best: Option<(char, std::time::SystemTime)> = None;
    for c in existing_drives() {
        let p = PathBuf::from(format!("{c}:\\{rel}"));
        if let Ok(md) = p.metadata() {
            if let Ok(t) = md.modified() {
                if best.as_ref().is_none_or(|(_, bt)| t > *bt) {
                    best = Some((c, t));
                }
            }
        }
    }
    best.map(|(c, t)| {
        // 时间给人看：0.6.35 这里直接打 `SystemTime` 的 unix 秒（1797819779），现场日志里
        // 看不出是几号几点。这里不打绝对时间（PE 里没时区数据，换算出来容易骗人），
        // 直接按「多久之前写进去的」算，够判断是不是这一轮刚写的。
        let ago = std::time::SystemTime::now()
            .duration_since(t)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        (c, format!("该 BCD 是 {ago} 秒前写入的"))
    })
}

/// 路径归一化，只用于“两个路径是不是同一个盘”的比较：
/// 统一斜杠、去掉 `\\?\` / `\??\` 前缀、消掉 `.` 段、去掉末尾分隔符、转小写
/// （Windows 不区分大小写）。
///
/// 这些前缀和 `.` 段是差分盘里记父盘路径时常见的写法（`.\win10.vhdx`、
/// `\\?\C:\vhd\a.vhdx`），不消掉就会把同一个盘当成两张，父盘保护就漏了。
fn norm_vhd_path(s: &str) -> String {
    let t = s.trim().replace('/', "\\");
    let mut t = t.as_str();
    for p in [r"\\?\UNC\", r"\\?\", r"\??\", r"\\."] {
        if let Some(rest) = t.strip_prefix(p) {
            t = rest;
            break;
        }
    }
    let parts: Vec<&str> = t
        .split('\\')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    parts.join("\\").to_lowercase()
}

/// 给外部比对用的键：`parents_with_children()` 返回的 map 就是这个键。
pub fn norm_vhd_key(p: &Path) -> String {
    norm_vhd_path(&p.to_string_lossy())
}

/// 文件名（小写）。差分盘里记的父盘路径常常是**别的盘符/别的目录**下的同一张盘
/// （PE 里差分、系统里看就是另一套盘符），完整路径对不上，只能靠文件名认。
fn name_key(s: &str) -> Option<String> {
    Path::new(s)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
}

/// 路径最后一级目录名（小写），用于“同名盘有多个时，优先认目录名也相同的那个”。
fn dir_key(s: &str) -> Option<String> {
    Path::new(s)
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_lowercase())
}

/// 在一张“父盘 → 子盘”表里查这张镜像是不是父盘，是就返回它的一个子盘。
///
/// 先按完整路径精确匹配；对不上再按文件名兜底 —— 子盘里记的父盘路径来自**创建它的
/// 那个环境**，盘符（D:/C:）和上层目录都可能跟当前不一样，只比完整路径会把父子关系
/// 漏掉，父盘保护就形同虚设（0.6.12 首版就是这么漏的）。
pub fn parent_lookup(
    map: &std::collections::HashMap<String, PathBuf>,
    path: &Path,
) -> Option<PathBuf> {
    let me = norm_vhd_path(&path.to_string_lossy());
    if let Some(c) = map.get(&me) {
        return Some(c.clone());
    }
    // 换盘符：记录里是 `d:\vhd\a.vhdx`，当前看是 `c:\vhd\a.vhdx`
    let no_drive = |s: &str| match s.find(':') {
        Some(1) => s[2..].to_string(),
        _ => s.to_string(),
    };
    let want = no_drive(&me);
    if let Some((_, c)) = map.iter().find(|(k, _)| no_drive(k) == want) {
        return Some(c.clone());
    }
    // 连目录都换了：只能靠文件名，且必须唯一才认
    let nk = name_key(&me)?;
    let mut hits = map
        .iter()
        .filter(|(k, _)| name_key(k).as_deref() == Some(nk.as_str()));
    let first = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    Some(first.1.clone())
}

/// 一批候选镜像里，哪些是**已经被差分成子盘的父盘**：父盘归一化路径 → 它的一个子盘。
///
/// 为什么要挑出来：差分盘的子盘记录着“创建时父盘长什么样”，父盘一旦被启动、
/// 写入了新内容，所有子盘立刻失效（轻则启动蓝屏，重则父盘链一路作废）。
/// 而扫描目录时父子盘往往并排躺着，用户勾“全部加入”很容易把父盘也勾进去，
/// 之后随手选中它启动就把自己的差分体系毁了。
///
/// 判据是每个盘自己记录的父盘路径（VHD 读 footer 定位器，VHDX 读父盘定位器）。
/// 匹配分四级，越靠后越保守：
///   1. 完整路径一致（最可靠）；
///   2. 去掉盘符后一致（PE 里差分记成 `D:\vhd\a.vhdx`、系统里看是 `C:\vhd\a.vhdx`）；
///   3. 文件名 + 最后一级目录名一致（连上层目录都变了）；
///   4. 文件名在候选里唯一（连目录都搬了）。
///
/// 某一级出现歧义就降到下一级，降到底还有歧义就**不认**——宁可漏保护，也不误拦正常操作。
/// （0.6.12 首版只做第 1 级，PE 里父子盘盘符和创建时不一样就认不出，实测漏检。）
pub fn parents_with_children(
    paths: &[PathBuf],
) -> std::collections::HashMap<String, PathBuf> {
    // 先读一遍所有盘的父盘记录，再统一匹配：候选集合要完整才好判断唯一性
    let mut recs: Vec<(PathBuf, PathBuf)> = Vec::new(); // (子盘, 父盘路径)
    for p in paths {
        let Ok(vi) = vhd_core::vhd_info(p) else {
            continue;
        };
        let Some(par) = vi.parent else { continue };
        if par.trim().is_empty() {
            continue;
        }
        let mut full = PathBuf::from(par.replace('/', "\\"));
        if full.is_relative() {
            if let Some(dir) = p.parent() {
                full = dir.join(full);
            }
        }
        recs.push((p.clone(), full));
    }
    match_parents(paths, &recs)
}

/// 真正的匹配逻辑（纯路径运算，便于单测）：`recs` 是 (子盘, 它记录的父盘路径)。
///
/// 匹配分四级，越往后越保守；同级出现歧义就降级，降到还歧义就**不认**
/// （宁可漏保护，也不误拦正常操作）。
fn match_parents(
    paths: &[PathBuf],
    recs: &[(PathBuf, PathBuf)],
) -> std::collections::HashMap<String, PathBuf> {
    let key_of = |p: &Path| norm_vhd_path(&p.to_string_lossy());
    // 去掉盘符的前半段：`c:\vhd\a.vhdx` → `\vhd\a.vhdx`
    let no_drive = |s: &str| match s.find(':') {
        Some(1) => s[2..].to_string(),
        _ => s.to_string(),
    };
    let mut out: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    for (child, par) in recs {
        let ck = key_of(child);
        let pk = key_of(par);
        // 候选里排除子盘自己，避免“自己的父盘是自己”
        let cands: Vec<&PathBuf> = paths.iter().filter(|q| key_of(q) != ck).collect();
        if cands.is_empty() {
            continue;
        }
        // 1) 完整路径一致
        let mut pick = cands.iter().find(|q| key_of(q) == pk).copied();
        // 2) 去掉盘符后一致（换盘符：PE 里 D:\vhd\a.vhdx，系统里 C:\vhd\a.vhdx）
        if pick.is_none() {
            let want = no_drive(&pk);
            pick = cands.iter().find(|q| no_drive(&key_of(q)) == want).copied();
        }
        // 3) 文件名 + 最后一级目录名一致（连盘符带上层目录都变了）
        if pick.is_none() {
            let (Some(pn), pd) = (
                name_key(&pk),
                dir_key(&pk),
            ) else {
                continue;
            };
            let hits: Vec<&PathBuf> = cands
                .iter()
                .filter(|q| name_key(&key_of(q)).as_deref() == Some(pn.as_str()))
                .copied()
                .collect();
            if hits.len() == 1 {
                pick = Some(hits[0]);
            } else {
                let same_dir: Vec<&&PathBuf> = hits
                    .iter()
                    .filter(|q| dir_key(&key_of(q)) == pd)
                    .collect();
                if same_dir.len() == 1 {
                    pick = Some(*same_dir[0]);
                }
            }
        }
        // 4) 文件名在候选里唯一
        if pick.is_none() {
            if let Some(pn) = name_key(&pk) {
                let hits: Vec<&PathBuf> = cands
                    .iter()
                    .filter(|q| name_key(&key_of(q)).as_deref() == Some(pn.as_str()))
                    .copied()
                    .collect();
                if hits.len() == 1 {
                    pick = Some(hits[0]);
                }
            }
        }
        if let Some(q) = pick {
            out.entry(key_of(q)).or_insert_with(|| child.clone());
        }
    }
    out
}

/// 一个目录里所有镜像的“父盘 → 子盘”表。
///
/// 目录扫一次就够：体检要连着看好几条启动项，它们通常指向同一个 `X:\vhd`，
/// 每条都去列一遍目录、读一遍邻居镜像头部会明显拖慢体检。
pub fn children_in_dir(dir: &Path) -> std::collections::HashMap<String, PathBuf> {
    let mut files = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let c = e.path();
            let ok = c
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("vhdx") || x.eq_ignore_ascii_case("vhd"));
            if ok && c.is_file() {
                files.push(c);
            }
        }
    }
    parents_with_children(&files)
}

/// 这条镜像是不是某个子盘的父盘？是就返回那个子盘路径。
///
/// 单条加入时用：只看**同一目录**（差分盘默认就跟父盘放一起，扫全盘成本太高），
/// 目录内按文件名比对，所以父盘记录里写的是别的盘符也认得出。
pub fn parent_of_some_child(path: &Path) -> Option<PathBuf> {
    let dir = path.parent()?;
    parent_lookup(&children_in_dir(dir), path)
}

/// 扫描常见目录下的 VHD/VHDX（默认 `X:\vhd`），供批量加入引导菜单。
pub fn scan_vhdx(extra: &[String]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = extra.iter().map(PathBuf::from).collect();
    for letter in existing_drives() {
        dirs.push(PathBuf::from(format!("{letter}:\\vhd")));
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let ok = p
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("vhdx") || x.eq_ignore_ascii_case("vhd"));
            if ok && p.is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 批量把 VHDX 加进引导菜单，已存在的直接跳过。
/// 返回（新增数量, 跳过数量）。
pub fn add_vhdx_batch(
    paths: &[PathBuf],
    efi: bool,
    store: Option<&Path>,
    log: &mut Vec<String>,
) -> Result<(usize, usize)> {
    ensure_admin()?;
    let mut added = 0usize;
    let mut skipped = 0usize;
    // 0.6.39：已有条目里顺手核对过菜单的条数（不新增条目，只修 displayorder）
    let mut repaired = 0usize;
    // 本批已成功的（路径描述, 标识符），用于发现“两条拿到同一个标识符”
    let mut seen: Vec<(String, String)> = Vec::new();
    let before = BcdSnap::take(store);
    log.push(format!(
        "[操作] 批量加入启动菜单：{} 个候选（{}）",
        paths.len(),
        if efi { "UEFI" } else { "BIOS" }
    ));
    // 先把“已经是别人的父盘”的挑出来，整批统一判一次，避免逐个重复读头
    let parents = parents_with_children(paths);
    for p in paths {
        if !p.is_file() {
            log.push(format!("跳过 {}：文件不存在", p.display()));
            skipped += 1;
            continue;
        }
        if parents.contains_key(&norm_vhd_path(&p.to_string_lossy())) {
            log.push(format!(
                "[跳过] {}：这张盘已经差分出了子盘，父盘一旦被启动写入，所有子盘立刻失效。\
                 只能把子盘的引导项加进菜单。",
                p.display()
            ));
            skipped += 1;
            continue;
        }
        if let Some(existing) = find_vhd_entry(p, store) {
            log.push(format!("跳过 {}：已有引导项 {existing}", p.display()));
            skipped += 1;
            // 0.6.39：「已有引导项」不等于「菜单里已经对了」。0.6.38 只在新建条目时做
            // 归并去重，已有条目这条分支直接跳过，于是“菜单被写脏后重加一次”根本不修。
            // 这里补一次核对，顺手把重复项清掉。
            match ensure_in_display_order(&existing, store) {
                Ok(()) => {
                    repaired += 1;
                    log.push(format!("[菜单] {existing} 已核对：在启动菜单里且只出现一次"));
                }
                Err(e) => log.push(format!("[菜单] {existing} 菜单核对失败：{e}")),
            }
            continue;
        }
        let name = format!(
            "Windows [{}]",
            p.file_name()
                .map_or_default(|s| s.to_string_lossy().to_string())
        );
        match add_vhd_entry(p, &name, Some(efi), store) {
            Ok(id) => {
                // 同一批里出现同一个标识符＝后一条把前一条改写掉了（0.6.35 PE 现场）。
                // 这种情况不能算“加好了”，必须点名报出来。
                if seen.iter().any(|(_, x)| x.eq_ignore_ascii_case(&id)) {
                    let who = seen
                        .iter()
                        .find(|(_, x)| x.eq_ignore_ascii_case(&id))
                        .map(|(n, _)| n.clone())
                        .unwrap_or_default();
                    log.push(format!(
                        "[重复] {} 与 {} 拿到同一个标识符 {id}：后加的覆盖了先加的，\
                         两条只有最后一条真正生效，请在 BCD 编辑器里核对后手工修正",
                        p.display(),
                        who
                    ));
                } else {
                    log.push(format!("已添加 {} -> {id}", p.display()));
                    if let Some(hint) = cross_disk_boot_hint(p, store) {
                        log.push(hint);
                    }
                    seen.push((p.display().to_string(), id));
                    added += 1;
                }
            }
            Err(e) => log.push(format!("添加 {} 失败：{e}", p.display())),
        }
    }
    let after = BcdSnap::take(store);
    log.push(format!(
        "[变化] 新增 {added} 项、跳过 {skipped} 项（其中 {repaired} 条已有项核对过菜单）；{}",
        describe_change(&before, &after)
    ));
    // 复核（0.6.36）：菜单项数增量必须等于成功条数，且 displayorder 里不该有重复标识符。
    // 0.6.35 PE 现场正是「新增 2、菜单 1→3、两条同一个 GUID」——只报“已添加”会让人以为
    // 两张盘都进了菜单，实际只进去一张。
    // 0.6.39：修过菜单（repaired）的那一批，增量可能为负（去重删掉了重复项），
    // 这时不再拿增量去对“新增条数”，改为单独报一句。
    let gained = after.order.len() as i64 - before.order.len() as i64;
    if repaired > 0 {
        log.push(format!(
            "[复核] 已有引导项 {repaired} 条走过菜单归并（本次菜单净变化 {gained:+} 项，\
             重复项已清掉）"
        ));
    } else if gained != added as i64 {
        log.push(format!(
            "[复核] 启动菜单只多了 {gained} 项，与新增 {added} 项对不上；\
             请打开 BCD 编辑器逐条核对（菜单里有条目没真正生效）"
        ));
    }
    let mut dup_ids: Vec<String> = Vec::new();
    for (i, id) in after.order.iter().enumerate() {
        if after.order[..i].iter().any(|x| x.eq_ignore_ascii_case(id)) {
            dup_ids.push(id.clone());
        }
    }
    if !dup_ids.is_empty() {
        dup_ids.dedup();
        log.push(format!(
            "[复核] displayorder 里有重复标识符 {}：开机菜单会出现两条一样的项，\
             请用 BCD 编辑器删掉多余的那条",
            dup_ids.join(" ")
        ));
    }
    Ok((added, skipped))
}

/// 自动给 ESP 分配一个盘符（默认 S），返回分配到的盘符。
///
/// 三步：(1) 扫描出来的 ESP 已经有盘符就直接用；(2) 没有盘符就用卷 GUID 直接挂
/// （`SetVolumeMountPointW`，不依赖 diskpart 的英文关键字）；
/// (3) 还不行才退回 diskpart `list volume` 找 FAT32+System 卷再 assign。
pub fn mount_esp(preferred: char) -> Result<char> {
    ensure_admin()?;
    let pref = preferred.to_ascii_uppercase();

    if let Some(esp) = scan().esps.first() {
        if let Some(l) = esp.letter {
            return Ok(l);
        }
        if let Some(l) = win::free_letter(pref) {
            if win::mount_volume_to_letter(esp.root(), l)
                && Path::new(&format!("{l}:\\EFI")).is_dir()
            {
                return Ok(l);
            }
        }
    }

    let tmp = std::env::temp_dir().join("vhd1k-esp.txt");
    std::fs::write(&tmp, "list volume\r\nexit\r\n").map_err(|e| Error::Run(e.to_string()))?;
    let out = Command::new(win::resolve_command("diskpart.exe"))
        .arg("/s")
        .arg(&tmp)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::Run(e.to_string()))?;
    let _ = std::fs::remove_file(&tmp);
    let text = win::oem_to_string(&out.stdout) + &win::oem_to_string(&out.stderr);

    // 先看是不是已经挂好了
    for line in text.lines() {
        let t = line.trim();
        if !t.starts_with("Volume ") {
            continue;
        }
        let cols: Vec<&str> = t.split_whitespace().collect();
        if cols.len() >= 6 && cols[1].len() == 1 {
            let letter = cols[1].chars().next().unwrap_or('\0');
            if Path::new(&format!("{letter}:\\EFI\\Microsoft\\Boot")).is_dir() {
                return Ok(letter);
            }
        }
    }

    // 找 ESP 卷号
    let vol = pick_esp_volume(&text).ok_or_else(|| {
        Error::Run("没有找到可挂载的 ESP（FAT32 + System）。请在磁盘管理里确认分区类型".to_string())
    })?;

    let mut letter = pref;
    for _ in 0..20 {
        if !Path::new(&format!("{letter}:\\")).exists() {
            break;
        }
        letter = if letter == 'Z' { 'S' } else { (letter as u8 + 1) as char };
    }

    let script = format!(
        "select volume {vol}\r\nassign letter={letter}\r\nexit\r\n"
    );
    let tmp2 = std::env::temp_dir().join("vhd1k-esp2.txt");
    std::fs::write(&tmp2, script).map_err(|e| Error::Run(e.to_string()))?;
    let out2 = Command::new(win::resolve_command("diskpart.exe"))
        .arg("/s")
        .arg(&tmp2)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::Run(e.to_string()))?;
    let _ = std::fs::remove_file(&tmp2);
    let text2 = win::oem_to_string(&out2.stdout) + &win::oem_to_string(&out2.stderr);
    if !out2.status.success() || !Path::new(&format!("{letter}:\\")).exists() {
        return Err(Error::Run(format!(
            "给卷 {vol} 分配盘符 {letter}: 失败\n{}",
            text2.trim()
        )));
    }
    Ok(letter)
}

/// 从 `diskpart list volume` 的输出里挑出 ESP 的卷号。
///
/// 判据：FAT32 + 无盘符 + （Info 里有 System，或至少 Type 是 Partition）。
/// System 标记命中就立刻返回，因为那是真正的 EFI 系统分区。
fn pick_esp_volume(text: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for line in text.lines() {
        let t = line.trim();
        if !t.starts_with("Volume ") {
            continue;
        }
        let cols: Vec<&str> = t.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        // 形如：Volume 3   FAT32  Partition  300 MB  Healthy  System
        let has_letter = cols[2].len() == 1 && cols[2].chars().next().unwrap().is_ascii_uppercase();
        let fat32 = cols.iter().any(|c| c.eq_ignore_ascii_case("FAT32"));
        let system = cols.iter().any(|c| c.eq_ignore_ascii_case("System"));
        let partition = cols.iter().any(|c| c.eq_ignore_ascii_case("Partition"));
        if !has_letter && fat32 {
            let num = cols[1].to_string();
            if system {
                return Some(num);
            }
            if partition && fallback.is_none() {
                fallback = Some(num);
            }
        }
    }
    fallback
}

fn timestamp() -> String {
    // 不引入 chrono：直接用 SystemTime 秒数 + 进程号，够唯一
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs}")
}

// ===================== UEFI 固件启动项（NVRAM 里的 Boot####） =====================
//
// `bcdedit /enum firmware` 对“固件应用程序”类条目只给标识符和描述，不给 device/path——
// 因为真正的启动信息根本不在 BCD 里，而在 NVRAM 的 `Boot####` 变量里（EFI_LOAD_OPTION）。
// 所以这里直接读变量：属性 + 描述 + 设备路径（HardDrive 节点给出分区 GUID，FilePath 节点给出 .efi）。

/// NVRAM 里的一个固件启动项。
#[derive(Clone, Debug, Default)]
pub struct FwBootEntry {
    pub index: u16,
    pub description: String,
    /// 属性位 bit0：有效
    pub active: bool,
    /// 属性位 bit3：隐藏
    pub hidden: bool,
    pub partition_number: u32,
    pub partition_start: u64,
    pub partition_size: u64,
    /// GPT 分区 GUID（签名类型为 GPT 时才有）
    pub partition_guid: String,
    pub file_path: String,
    /// 没解析的节点摘要，排错用
    pub nodes: String,
    /// 变量原始字节，改属性时要原样写回
    pub raw: Vec<u8>,
}

impl FwBootEntry {
    pub fn var(&self) -> String {
        format!("Boot{:04X}", self.index)
    }

    /// `有效` / `隐藏` / `有效 · 隐藏` / `无效`
    pub fn attrs(&self) -> String {
        let mut v = Vec::new();
        if self.active {
            v.push("有效");
        } else {
            v.push("无效");
        }
        if self.hidden {
            v.push("隐藏");
        }
        v.join(" · ")
    }

    /// 位置描述：`磁盘偏移 1048576 · 100 MB · {guid}`
    pub fn position(&self) -> String {
        if self.partition_guid.is_empty() && self.partition_start == 0 {
            return String::new();
        }
        let size = self.partition_size / (1024 * 1024);
        format!(
            "分区 {} · 起始 {} 扇区 · {} MB · {}",
            self.partition_number,
            self.partition_start,
            size,
            if self.partition_guid.is_empty() {
                "MBR".to_string()
            } else {
                self.partition_guid.clone()
            }
        )
    }
}

/// 去掉花括号并小写，方便和 BCD 标识符比对。
pub fn norm_guid(s: &str) -> String {
    s.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_ascii_lowercase()
}

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off + 8)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Some(u64::from_le_bytes(a))
}

fn utf16_at(b: &[u8], start: usize, end: usize) -> String {
    let end = end.min(b.len());
    if start >= end {
        return String::new();
    }
    let raw = &b[start..end];
    let mut v = Vec::with_capacity(raw.len() / 2);
    let mut i = 0;
    while i + 1 < raw.len() {
        let c = u16::from_le_bytes([raw[i], raw[i + 1]]);
        if c == 0 {
            break;
        }
        v.push(c);
        i += 2;
    }
    String::from_utf16_lossy(&v)
}

fn guid_text(b: &[u8]) -> String {
    if b.len() < 16 {
        return String::new();
    }
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 解析 EFI_LOAD_OPTION。布局：
/// `Attributes u32 | FilePathListLength u16 | Description(UTF-16, NUL 结尾) | 设备路径`
pub fn parse_load_option(bytes: &[u8], index: u16) -> Option<FwBootEntry> {
    if bytes.len() < 6 {
        return None;
    }
    let attrs = u32_at(bytes, 0)?;
    let path_len = u16_at(bytes, 4)? as usize;

    // 描述从偏移 6 开始，直到 UTF-16 的 0
    let mut desc_end = 6;
    while desc_end + 1 < bytes.len() {
        if bytes[desc_end] == 0 && bytes[desc_end + 1] == 0 {
            break;
        }
        desc_end += 2;
    }
    let description = utf16_at(bytes, 6, desc_end);
    let path_start = desc_end + 2;
    let path_end = (path_start + path_len).min(bytes.len());

    let mut e = FwBootEntry {
        index,
        description,
        active: attrs & 0x1 != 0,
        hidden: attrs & 0x8 != 0,
        raw: bytes.to_vec(),
        ..Default::default()
    };

    let mut off = path_start;
    while off + 4 <= path_end {
        let ty = bytes[off];
        let sub = bytes[off + 1];
        let len = u16_at(bytes, off + 2)? as usize;
        if len < 4 || off + len > path_end {
            break;
        }
        if ty == 0x7F {
            break;
        }
        match (ty, sub) {
            // Media / HardDrive：分区号 + 起始 + 大小 + 签名
            (4, 1) if len >= 42 => {
                e.partition_number = u32_at(bytes, off + 4).unwrap_or(0);
                e.partition_start = u64_at(bytes, off + 8).unwrap_or(0);
                e.partition_size = u64_at(bytes, off + 16).unwrap_or(0);
                let sig_type = bytes[off + 41];
                if sig_type == 2 {
                    e.partition_guid = guid_text(&bytes[off + 24..off + 40]);
                }
            }
            // Media / FilePath：UTF-16 路径
            (4, 4) => {
                e.file_path = utf16_at(bytes, off + 4, off + len);
            }
            _ => {
                if !e.nodes.is_empty() {
                    e.nodes.push(',');
                }
                e.nodes.push_str(&format!("{ty:x}:{sub:x}"));
            }
        }
        off += len;
    }
    Some(e)
}

/// 读 NVRAM 里所有 Boot#### 项，按 BootOrder 排序。
///
/// 不判断“当前是不是 UEFI 引导”：变量本身跟引导方式无关，
/// 有些机器用 CSM/Legacy 引导但 NVRAM 里仍有 UEFI 启动项（BOOTICE 能看到的就是这些）。
/// 读不到（非管理员 / 固件不给）就返回空表，由界面提示。
pub fn firmware_boot_entries() -> Vec<FwBootEntry> {
    win::enable_firmware_privilege();

    let mut order: Vec<u16> = match win::read_firmware_variable("BootOrder") {
        Some(b) => b
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect(),
        None => Vec::new(),
    };
    // BootOrder 漏掉的项也补上，避免“设备存在但列表里看不到”
    // 扫到 0x0100：个别固件把启动项编到 0x0080 以上，漏掉的话改顺序会丢项
    for i in 0u16..0x0100 {
        if !order.contains(&i) {
            order.push(i);
        }
    }

    let mut out = Vec::new();
    for idx in order {
        let name = format!("Boot{idx:04X}");
        if let Some(raw) = win::read_firmware_variable(&name) {
            // 不要再按“描述或文件非空”过滤：变量存在但解析不出描述时，
            // 一旦从列表里消失，改顺序时它就会被挤到末尾（甚至看着像丢了启动项）。
            if raw.len() >= 6 {
                if let Some(e) = parse_load_option(&raw, idx) {
                    out.push(e);
                }
            }
        }
    }
    out
}

/// 当前能不能读固件变量（管理员 + 特权拿得到）。用于界面区分“没权限”和“真没有项”。
pub fn nvram_readable() -> bool {
    win::enable_firmware_privilege() && win::read_firmware_variable("BootOrder").is_some()
}

/// 某个 Boot#### 变量是否真实存在。
pub fn nvram_exists(index: u16) -> bool {
    win::read_firmware_variable(&format!("Boot{index:04X}")).is_some()
}

/// 按 BCD 固件条目的标识符找对应的 NVRAM 项。
/// bcdedit 给固件应用程序编的标识符就是那份分区签名的 GUID，
/// 所以直接拿分区 GUID 比对；个别固件给的是别的 GUID 时只能靠描述兜底。
pub fn fw_entry_for<'a>(id: &str, entries: &'a [FwBootEntry]) -> Option<&'a FwBootEntry> {
    let key = norm_guid(id);
    entries
        .iter()
        .find(|e| !e.partition_guid.is_empty() && norm_guid(&e.partition_guid) == key)
}

// ---- NVRAM 写：顺序 / 下次启动 / 删除 / 有效·隐藏 ----
//
// 为什么要自己做：`bcdedit /enum firmware` 在有些机器上根本打不开启动配置数据存储
// （报“系统找不到指定的文件”），BOOTICE 之类能读到，是因为它们直接读 NVRAM。
// 既然读已经直读了，写也直写 BootOrder / Boot#### / BootNext，不依赖 bcdedit。

fn need_nvram() -> Result<()> {
    win::enable_firmware_privilege();
    Ok(())
}

/// 当前的 BootNext（一次性启动项），没有则 None。
pub fn nvram_next() -> Option<u16> {
    win::read_firmware_variable("BootNext").and_then(|b| {
        if b.len() >= 2 {
            Some(u16::from_le_bytes([b[0], b[1]]))
        } else {
            None
        }
    })
}

/// 当前的 BootOrder（原样，不做补齐）。
pub fn nvram_order() -> Vec<u16> {
    win::read_firmware_variable("BootOrder")
        .map_or_default(|b| {
            b.as_chunks::<2>().0.iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect()
        })
}

fn write_order(order: &[u16]) -> Result<()> {
    let mut bytes = Vec::with_capacity(order.len() * 2);
    for i in order {
        bytes.extend_from_slice(&i.to_le_bytes());
    }
    if win::write_firmware_variable("BootOrder", &bytes) {
        Ok(())
    } else {
        Err(Error::Failed(format!(
            "写 BootOrder 失败：{}",
            win::explain_error(win::last_error())
        )))
    }
}

/// 重写启动顺序。`order` 是 Boot#### 序号列表。
///
/// 安全阀：当前 BootOrder 里若有 `order` 没包含的项，一律补到末尾，
/// 绝不因为界面只认识一部分条目就把别的启动项从顺序里抹掉。
/// 但补之前先确认 Boot#### 变量真的存在——BootOrder 里残留的僵尸序号
/// （变量已删、序号没删）如果原样带进去，固件会整笔拒绝写入，
/// 表现出来就是“顺序怎么都调不动”。
pub fn nvram_set_order(order: &[u16]) -> Result<()> {
    need_nvram()?;
    let current = nvram_order();
    let mut out: Vec<u16> = order.to_vec();
    for i in current {
        if !out.contains(&i) && nvram_exists(i) {
            out.push(i);
        }
    }
    if out.is_empty() {
        return Err(Error::Failed("启动顺序为空，拒绝写入".to_string()));
    }
    write_order(&out)?;

    // 写完立刻回读比对：有些固件/安全策略会“接受写入但内容不变”，
    // 光看 SetFirmwareEnvironmentVariable 返回值是 TRUE 会误判成功。
    let back = nvram_order();
    if back != out {
        let fmt = |v: &[u16]| {
            v.iter()
                .map(|i| format!("{i:04X}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        return Err(Error::Failed(format!(
            "BootOrder 写入后回读不一致，固件可能拒绝了写入。\n期望：{}\n实际：{}",
            fmt(&out),
            fmt(&back)
        )));
    }
    Ok(())
}

/// 指定下一次启动项（BootNext）。传 None 表示清除。
pub fn nvram_set_next(index: Option<u16>) -> Result<()> {
    need_nvram()?;
    if let Some(i) = index {
        // 指向不存在的项，开机时固件会跳过它，看起来就像“没生效”
        if !nvram_exists(i) {
            return Err(Error::Failed(format!(
                "Boot{i:04X} 变量不存在，不能设为下次启动"
            )));
        }
    }
    let ok = match index {
        Some(i) => win::write_firmware_variable("BootNext", &i.to_le_bytes()),
        None => win::delete_firmware_variable("BootNext"),
    };
    if !ok {
        return Err(Error::Failed(format!(
            "写 BootNext 失败：{}",
            win::explain_error(win::last_error())
        )));
    }
    // 回读校验：固件没接受时这里能立刻看出来
    if nvram_next() != index {
        return Err(Error::Failed("BootNext 写入后回读不一致".to_string()));
    }
    Ok(())
}

/// 删除一个启动项：先从 BootOrder 摘掉，再删 Boot#### 变量。
pub fn nvram_delete(index: u16) -> Result<()> {
    need_nvram()?;
    let mut order = nvram_order();
    let before = order.len();
    order.retain(|&i| i != index);
    if order.len() != before {
        write_order(&order)?;
    }
    // 删掉的项如果正被 BootNext 指着，必须一并清掉，否则下次开机固件会找空项
    if nvram_next() == Some(index) {
        let _ = nvram_set_next(None);
    }
    let name = format!("Boot{index:04X}");
    if !win::delete_firmware_variable(&name) {
        return Err(Error::Failed(format!(
            "删除 {name} 失败：{}",
            win::explain_error(win::last_error())
        )));
    }
    Ok(())
}

/// 改“有效 / 隐藏”两个属性位，其余字节原样写回。
pub fn nvram_set_flags(index: u16, active: bool, hidden: bool) -> Result<()> {
    need_nvram()?;
    let name = format!("Boot{index:04X}");
    let raw = win::read_firmware_variable(&name)
        .ok_or_else(|| Error::Failed(format!("读不到 {name}")))?;
    if raw.len() < 4 {
        return Err(Error::Failed(format!("{name} 长度异常")));
    }
    let mut attrs = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    attrs = if active { attrs | 0x1 } else { attrs & !0x1 };
    attrs = if hidden { attrs | 0x8 } else { attrs & !0x8 };
    let mut data = raw;
    data[0..4].copy_from_slice(&attrs.to_le_bytes());
    if win::write_firmware_variable(&name, &data) {
        Ok(())
    } else {
        Err(Error::Failed(format!(
            "写 {name} 失败：{}",
            win::explain_error(win::last_error())
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.6.36：`bcdedit /copy` 的输出里只认形状正确的 GUID 才继续往下写。
    /// 0.6.35 PE 现场出现过「两条不同 VHDX 拿到同一个标识符」，先卡住形状再卡新旧。
    #[test]
    fn guid形状校验() {
        assert!(is_guid("{6fffb4dd-fce5-11f1-92ee-a677e5f9a87d}"));
        assert!(is_guid("  {6FFFB4DD-FCE5-11F1-92EE-A677E5F9A87D} "));
        // 别名 / 被截断 / 花括号里塞了别的字，都不要
        assert!(!is_guid("{current}"));
        assert!(!is_guid("{bootmgr}"));
        assert!(!is_guid("{6fffb4dd-fce5-11f1-92ee-a677e5f9a87}"));
        assert!(!is_guid("6fffb4dd-fce5-11f1-92ee-a677e5f9a87d"));
        assert!(!is_guid(""));
    }

    /// 0.6.37：displayorder 里写着 `{current}` 时要认成真实 GUID，否则同一条会被
    /// 判成“不在菜单里”而重复 append（0.6.35 PE 现场菜单里 win10.vhdx 出现两遍）。
    #[test]
    fn 别名互认() {
        let g = "{6fffb4dd-fce5-11f1-92ee-a677e5f9a87d}";
        let order = vec![
            "{current}".to_string(),
            g.to_string(),
            g.to_string(),
        ];
        let r = resolve_aliases(&order, Some(g));
        assert_eq!(r.iter().filter(|x| x.eq_ignore_ascii_case(g)).count(), 3);
        assert!(r.iter().any(|x| x.eq_ignore_ascii_case(g)));
        // 拿不到真实 GUID 时保持原样，不能瞎认
        assert_eq!(resolve_aliases(&order, None)[0], "{current}");
        assert_eq!(
            resolve_aliases(&["{default}".to_string()], Some(g))[0],
            g
        );
    }

    /// 0.6.38：displayorder 归并——重复项清掉、缺的补进末尾、已有的不动顺序。
    #[test]
    fn 菜单归并去重() {
        let a = "{6fffb4dc-fce5-11f1-92ee-a677e5f9a87d}".to_string();
        let b = "{6fffb4dd-fce5-11f1-92ee-a677e5f9a87d}".to_string();
        let c = "{6fffb4de-fce5-11f1-92ee-a677e5f9a87d}".to_string();

        // 现场原状：{current} + b + b（b 出现两遍，c 压根不在）
        let order = vec!["{current}".to_string(), b.clone(), b.clone()];
        let (list, changed, present) = merge_order(&order, &c, Some(&a));
        assert!(changed && !present);
        assert_eq!(list, vec!["{current}".to_string(), b.clone(), c.clone()]);

        // 同一条被写了两遍：只清重复，目标已在表内就不再追加
        let (list, changed, present) = merge_order(&order, &a, Some(&a));
        assert!(changed && present); // {current} 就是 a，剩下的 b 只留一份
        assert_eq!(list, vec!["{current}".to_string(), b.clone()]);

        // 干净的表：不动
        let clean = vec!["{current}".to_string(), b.clone(), c.clone()];
        let (list, changed, present) = merge_order(&clean, &c, Some(&a));
        assert!(!changed && present);
        assert_eq!(list, clean);

        // 拿不到 default 时不能瞎认 {current}，也不能把它当目标的替身
        let (list, changed, present) = merge_order(&["{current}".to_string()], &a, None);
        assert!(changed && !present);
        assert_eq!(list, vec!["{current}".to_string(), a.clone()]);
    }

    /// 0.6.40：菜单外的条目也算“已有”。现场把 displayorder 写脏后 `9ea29032` 被挤出菜单，
    /// `/enum /v` 看不见它，于是同一个 VHDX 又多建了一条 `9ea29033`。
    #[test]
    fn 菜单外条目也算已有() {
        let mk = |id: &str, dev: &str| EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: id.to_string(),
            fields: vec![("device".to_string(), dev.to_string())],
        };
        let want = path_tail(Path::new("E:\\vhd\\Win10ltsc.vhdx"));
        let all = vec![mk(
            "{9ea29032-fcef-11f1-876d-c77b109b2283}",
            "vhd=[E:]\\vhd\\Win10ltsc.vhdx,locate=custom:22000002",
        )];
        assert_eq!(
            vhd_id_in(&all, &want).as_deref(),
            Some("{9ea29032-fcef-11f1-876d-c77b109b2283}")
        );
        // 盘符变了也算同一张盘（比较的是去掉盘符的尾巴）
        let other = vec![mk("{x}", "vhd=[F:]\\vhd\\Win10ltsc.vhdx")];
        assert_eq!(vhd_id_in(&other, &want).as_deref(), Some("{x}"));
        // 别的盘不算
        let wrong = vec![mk("{y}", "vhd=[E:]\\vhd\\win10.vhdx")];
        assert!(vhd_id_in(&wrong, &want).is_none());
    }

    /// 0.6.41：清重复项时必须保留菜单里那条，否则会把菜单项删掉、留下看不见的孤儿。
    #[test]
    fn 清重复保留菜单项() {
        let a = "{9ea29032-fcef-11f1-876d-c77b109b2283}";
        let b = "{9ea29033-fcef-11f1-876d-c77b109b2283}";
        let order = vec!["{default}".to_string(), b.to_string()];
        // 原始判定“保留 a、删 b”，但 b 在菜单里 → 要反过来
        assert_eq!(pick_keep(a, b, &order), (b, a));
        // 反过来就不会乱动
        assert_eq!(pick_keep(b, a, &order), (b, a));
        // 两条都不在菜单里：维持原判
        let empty: Vec<String> = Vec::new();
        assert_eq!(pick_keep(a, b, &empty), (a, b));
    }

    /// 0.6.42：两条重复项都在菜单里时，删掉的那条必须同时从 displayorder 摘掉，
    /// 否则开机菜单留一行点不进去的死条目（2026-12-21 现场：0.6.29 新建启动项把
    /// `9ea29034` 也写进了菜单，菜单变成 4 项）。
    #[test]
    fn 清重复同步摘菜单() {
        let a = "{9ea29031-fcef-11f1-876d-c77b109b2283}".to_string();
        let b = "{9ea29034-fcef-11f1-876d-c77b109b2283}".to_string();
        let d = "{50d55f5a-fcef-11f1-876d-c77b109b2283}".to_string();
        let order = vec![d.clone(), a.clone(), b.clone()];
        // 两条都在菜单里 → pick_keep 维持原判（删较新的 b）
        assert_eq!(pick_keep(&a, &b, &order), (a.as_str(), b.as_str()));
        let (next, changed) = drop_from_menu(&order, &b);
        assert!(changed);
        assert_eq!(next, vec![d.clone(), a.clone()]);
        // 不在菜单里的那条：表不动
        let (same, changed) = drop_from_menu(&next, &b);
        assert!(!changed);
        assert_eq!(same, next);
        // 大小写不同也要认出来是同一条
        let (next2, changed) = drop_from_menu(&next, &a.to_uppercase());
        assert!(changed);
        assert_eq!(next2, vec![d.clone()]);
    }

    /// 0.6.44：`/enum all /v` 里 `displayorder` 的当前项可能打成 `{current}`，
    /// 要按“当前条目”的 device + path 回查真实 GUID（2026-12-21 15:36 现场）。
    #[test]
    fn 别名按元素特征回查() {
        let mk = |id: &str, kv: Vec<(&str, &str)>| EntryDetail {
            kind: "x".to_string(),
            id: id.to_string(),
            fields: kv
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let cur = mk(
            "{current}",
            vec![
                ("device", "partition=C:"),
                ("path", "\\Windows\\system32\\winload.exe"),
            ],
        );
        let sys = mk(
            "{50d55f5a-fcef-11f1-876d-c77b109b2283}",
            vec![
                ("device", "partition=C:"),
                ("path", "\\Windows\\system32\\winload.exe"),
            ],
        );
        // 恢复对象用 winresume.exe，不能跟它混
        let resume = mk(
            "{75ebbe48-fcef-11f1-876d-c77b109b2283}",
            vec![
                ("device", "partition=C:"),
                ("path", "\\Windows\\system32\\winresume.exe"),
            ],
        );
        let entries = vec![sys.clone(), resume.clone()];
        assert_eq!(
            match_by_device_path(&entries, &cur).as_deref(),
            Some(sys.id.as_str())
        );
        // 同一条设备/路径、但标识符本身是别名（`/enum all /v` 里正在运行那条会这么打）
        // 时不能回查到它自己，否则换完还是 `{current}`（0.6.45）
        let self_alias = mk(
            "{current}",
            vec![
                ("device", "partition=C:"),
                ("path", "\\Windows\\system32\\winload.exe"),
            ],
        );
        let with_alias = vec![self_alias, sys.clone(), resume];
        assert_eq!(
            match_by_device_path(&with_alias, &cur).as_deref(),
            Some(sys.id.as_str())
        );
        // 元素不全就不认，别乱配
        let blank = mk("{current}", vec![("device", "partition=C:")]);
        assert!(match_by_device_path(&entries, &blank).is_none());
    }

    /// 0.6.43：列表视图只取“菜单里的条目”时，不能靠 `/enum /v` 的输出范围
    /// —— 2026-12-21 现场它对“正在运行的那条”没吐块，C: 的 1809 直接从列表里消失。
    #[test]
    fn 菜单视图不含菜单外条目() {
        let mk = |id: &str, kv: Vec<(&str, &str)>| EntryDetail {
            kind: "x".to_string(),
            id: id.to_string(),
            fields: kv
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let mgr = mk(
            "{9dea862c-5cdd-4e70-acc1-f32b344d4795}",
            vec![
                (
                    "displayorder",
                    "{current} {9ea29035-fcef-11f1-876d-c77b109b2283} {9ea29033-fcef-11f1-876d-c77b109b2283}",
                ),
                ("default", "{50d55f5a-fcef-11f1-876d-c77b109b2283}"),
            ],
        );
        let sys = mk(
            "{50d55f5a-fcef-11f1-876d-c77b109b2283}",
            vec![("device", "partition=C:"), ("description", "Windows 10")],
        );
        let a = mk(
            "{9ea29035-fcef-11f1-876d-c77b109b2283}",
            vec![("device", "vhd=[D:]\\vhd\\win10.vhdx")],
        );
        let b = mk(
            "{9ea29033-fcef-11f1-876d-c77b109b2283}",
            vec![("device", "vhd=[E:]\\vhd\\Win10ltsc.vhdx")],
        );
        let orphan = mk(
            "{9ea29031-fcef-11f1-876d-c77b109b2283}",
            vec![("device", "vhd=[D:]\\vhd\\win10.vhdx")],
        );
        let entries = vec![mgr, sys.clone(), a.clone(), b.clone(), orphan.clone()];

        let menu = menu_ids(&entries);
        // `{current}` 要换成真实 GUID，否则那条 C: 系统对不上
        assert_eq!(menu, vec![sys.id.clone(), a.id.clone(), b.id.clone()]);

        let folded = view_ids(&entries, &menu, false);
        assert_eq!(folded.len(), 3);
        assert!(folded.iter().any(|x| x.eq_ignore_ascii_case(&sys.id)));
        assert!(!folded.iter().any(|x| x.eq_ignore_ascii_case(&orphan.id)));

        let all = view_ids(&entries, &menu, true);
        assert!(all.iter().any(|x| x.eq_ignore_ascii_case(&orphan.id)));
        assert!(all.iter().any(|x| x.eq_ignore_ascii_case(&sys.id)));
    }

    /// 0.6.51：Windows 自带对象要能认出身份（现场把「Windows 10 75ebbe48」当成重复项问了一次）
    #[test]
    fn 系统对象身份要认得() {
        let mk = |id: &str, kv: Vec<(&str, &str)>| EntryDetail {
            kind: "x".to_string(),
            id: id.to_string(),
            fields: kv
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        // 休眠恢复对象：GUID 是动态的，只能靠加载器认
        let resume = mk(
            "{75ebbe48-fd06-11f1-8980-806e6f6e6963}",
            vec![
                ("device", "partition=C:"),
                ("path", r"\Windows\system32\winresume.exe"),
            ],
        );
        assert_eq!(
            system_object_kind(&resume),
            Some("休眠恢复（winresume + hiberfil.sys）")
        );
        // 内存诊断 / 启动管理器 / 全局设置：按固定 GUID 认
        assert_eq!(
            system_object_kind(&mk(
                "{b2721d73-1db4-4c62-bf78-c548a880142d}",
                vec![]
            )),
            Some("内存诊断")
        );
        assert_eq!(
            system_object_kind(&mk("{9dea862c-5cdd-4e70-acc1-f32b344d4795}", vec![])),
            Some("启动管理器（菜单与默认项的容器）")
        );
        assert_eq!(
            system_object_kind(&mk(
                "{7ea2e1ac-2e61-4728-aaa3-896d9d0a9f0e}",
                vec![]
            )),
            Some("全局设置")
        );
        // 真正的系统启动项不是“系统对象”（否则右栏会给它挂一条误导说明）
        assert_eq!(
            system_object_kind(&mk(
                "{50d55f5b-fcef-11f1-876d-c77b109b2283}",
                vec![
                    ("device", "partition=C:"),
                    ("path", r"\Windows\system32\winload.exe"),
                ]
            )),
            None
        );
        // VHD 启动项同理
        assert_eq!(
            system_object_kind(&mk(
                "{9ea29035-fcef-11f1-876d-c77b109b2283}",
                vec![("osdevice", r"vhd=[D:]\vhd\win10.vhdx"), ("path", r"\Windows\system32\winload.exe")]
            )),
            None
        );
    }

    /// 0.6.50：`{bootmgr}` 的 `resumeobject` 指向不存在的对象要被认出来
    /// （2026-12-21 现场：resumeobject = 50d55f5a，store 里 13 个对象没它）。
    #[test]
    fn 悬空的resumeobject要认出来() {
        let mk = |id: &str, kv: Vec<(&str, &str)>| EntryDetail {
            kind: "x".to_string(),
            id: id.to_string(),
            fields: kv
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        const MGR: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";
        const DEAD: &str = "{50d55f5a-fcef-11f1-876d-c77b109b2283}";
        const SYS: &str = "{50d55f5b-fcef-11f1-876d-c77b109b2283}";
        const RES: &str = "{75ebbe48-fd06-11f1-8980-806e6f6e6963}";

        let entries = vec![
            mk(MGR, vec![("resumeobject", DEAD), ("default", SYS)]),
            mk(SYS, vec![("device", "partition=C:"), ("path", r"\Windows\system32\winload.exe")]),
            mk(RES, vec![("device", "partition=C:"), ("path", r"\Windows\system32\winresume.exe")]),
        ];
        let got = dangling_resume_object(&entries);
        assert_eq!(got, Some((DEAD.to_string(), Some(RES.to_string()))));

        // resumeobject 指向真实存在的对象 → 正常
        let ok = vec![
            mk(MGR, vec![("resumeobject", RES), ("default", SYS)]),
            mk(SYS, vec![("path", r"\Windows\system32\winload.exe")]),
            mk(RES, vec![("path", r"\Windows\system32\winresume.exe")]),
        ];
        assert!(dangling_resume_object(&ok).is_none());

        // 没有 resumeobject 元素、或者它被打成别名 → 不报
        let none = vec![mk(MGR, vec![("default", SYS)])];
        assert!(dangling_resume_object(&none).is_none());
        let alias = vec![mk(MGR, vec![("resumeobject", "{current}")])];
        assert!(dangling_resume_object(&alias).is_none());
    }

    /// 0.6.47：现场（16:31 日志）`displayorder` 里挂着一个**已不存在**的 `50d55f5a`，
    /// 而真正的系统条目 `50d55f5b` 根本没进菜单 —— 修菜单时只能写确实存在的条目，
    /// 可选把漏掉的那条补到末尾。
    #[test]
    fn 重写菜单只留存在的条目() {
        let mk = |id: &str, kv: Vec<(&str, &str)>| EntryDetail {
            kind: "x".to_string(),
            id: id.to_string(),
            fields: kv
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        const DEAD: &str = "{50d55f5a-fcef-11f1-876d-c77b109b2283}";
        const SYS: &str = "{50d55f5b-fcef-11f1-876d-c77b109b2283}";
        const A: &str = "{9ea29035-fcef-11f1-876d-c77b109b2283}";
        const B: &str = "{9ea29033-fcef-11f1-876d-c77b109b2283}";
        let mgr = mk(
            "{9dea862c-5cdd-4e70-acc1-f32b344d4795}",
            vec![
                ("displayorder", &format!("{DEAD} {A} {B}")[..]),
                ("default", SYS),
            ],
        );
        let entries = vec![
            mgr,
            mk(SYS, vec![("device", "partition=C:")]),
            mk(A, vec![("device", "vhd=[D:]\\vhd\\win10.vhdx")]),
            mk(B, vec![("device", "vhd=[E:]\\vhd\\Win10ltsc.vhdx")]),
        ];

        let (plan, dropped) = menu_repair_plan(&entries, None);
        assert_eq!(plan, vec![A.to_string(), B.to_string()]);
        assert_eq!(dropped, vec![DEAD.to_string()]);

        // 补进菜单：只补一次，重复调用不再变长
        let (plan, _) = menu_repair_plan(&entries, Some(SYS));
        assert_eq!(plan, vec![A.to_string(), B.to_string(), SYS.to_string()]);
        let (again, _) = menu_repair_plan(&entries, Some(A));
        assert_eq!(again, vec![A.to_string(), B.to_string()]);
        // 不存在的 id 不会被补进来（避免又写出一个死元素）
        let (bad, _) = menu_repair_plan(&entries, Some(DEAD));
        assert_eq!(bad, vec![A.to_string(), B.to_string()]);
    }

    /// 2026-12-18 现场：U 盘那份 BCD 排在第一位并被默认选中，OOBE 崩在 specialize。
    #[test]
    fn usb_store_ranks_last() {
        let mk = |p: &str, removable, system_volume, on_system_disk| StoreCandidate {
            path: PathBuf::from(p),
            removable,
            system_volume,
            on_system_disk,
        };
        let mut v = [
            mk("H:\\EFI\\Microsoft\\Boot\\BCD", true, false, Some(false)),
            mk("\\\\.\\Volume{x}\\Boot\\BCD", false, false, None),
            mk("C:\\Boot\\BCD", false, true, Some(true)),
        ];
        v.sort_by_key(store_rank);
        assert_eq!(v[0].path, PathBuf::from("C:\\Boot\\BCD"));
        assert_eq!(v[2].path, PathBuf::from("H:\\EFI\\Microsoft\\Boot\\BCD"));
        assert!(!v[0].suspicious());
        assert!(!v[1].suspicious()); // 判断不了就别扣帽子
        assert!(v[0].label().contains("系统卷"));
        assert!(v[2].suspicious());
        assert!(v[2].label().contains("可移动介质"));
    }
    #[test]
    fn parse_zh_enum() {
        let text = "Windows 启动管理器\n--------------------\n标识符                  {bootmgr}\ndevice                  partition=\\Device\\HarddiskVolume1\n\ndescription             Windows 11\n\nWindows 启动加载器\n--------------------\n标识符                  {current}\ndevice                  partition=C:\ndescription             Windows 11\n";
        let v = parse_entries(text);
        assert!(v.iter().any(|e| e.id == "{current}"));
        assert!(v.iter().any(|e| e.description.contains("Windows 11")));
    }

    #[test]
    fn vhd_loc_format() {
        let p = Path::new("D:\\vhd\\win11.vhdx");
        assert_eq!(vhd_location(p).unwrap(), "[D:]\\vhd\\win11.vhdx");
    }

    #[test]
    fn parse_details_full() {
        // 注意用 raw string：普通字符串里的行尾 `\` 会把续行缩进吃掉，
        // 而真实 bcdedit 的 displayorder 续行是缩进的，必须原样保留。
        let text = r#"Windows 启动管理器
--------------------
标识符                  {bootmgr}
device                  partition=\Device\HarddiskVolume1
description             Windows Boot Manager
locale                  zh-CN
default                 {aaa}
displayorder            {aaa}
                        {bbb}
timeout                 30

Windows 启动加载器
--------------------
标识符                  {bbb}
device                  vhd=[C:]\vhd\sys1.vhdx
path                    \WINDOWS\system32\winload.efi
description             Windows [sys1.vhdx]
testsigning             Yes
allowedinmemorysettings 0x15000075
systemroot              \WINDOWS
"#;

        let v = parse_details(text);
        assert_eq!(v.len(), 2);

        let mgr = &v[0];
        assert_eq!(mgr.id, "{bootmgr}");
        assert!(mgr.is_manager());
        assert_eq!(mgr.display_order(), vec!["{aaa}", "{bbb}"]);
        assert_eq!(mgr.get("timeout"), Some("30"));

        let loader = &v[1];
        assert_eq!(loader.title(), "Windows [sys1.vhdx]");
        assert!(loader.is_vhd());
        assert!(loader.flag("testsigning"));
        assert!(!loader.flag("detecthal"));
        assert_eq!(loader.val("path"), "\\WINDOWS\\system32\\winload.efi");
        assert_eq!(loader.val("allowedinmemorysettings"), "0x15000075");
    }

    #[test]
    fn pick_esp_from_diskpart() {
        let text = "  Volume ###  Ltr  Label        Fs     Type        Size     Status     Info\r\n  Volume 0     C    Win11        NTFS   Partition    102 GB  Healthy    Boot\r\n  Volume 1     D    data         NTFS   Partition    500 GB  Healthy\r\n  Volume 2                      FAT32  Partition    300 MB  Healthy    System\r\n  Volume 3                      FAT32  Partition    500 MB  Healthy\r\n";
        assert_eq!(pick_esp_volume(text).as_deref(), Some("2"));
        let text2 = "  Volume 3                      FAT32  Partition    500 MB  Healthy\r\n";
        assert_eq!(pick_esp_volume(text2).as_deref(), Some("3"));
        assert_eq!(
            pick_esp_volume("  Volume 0     C    Win11   NTFS  Partition  1 GB  Healthy"),
            None
        );
    }

    #[test]
    fn vhd_key_and_duplicates() {
        let mk = |id: &str, desc: &str, dev: &str, osdev: &str| EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: id.to_string(),
            fields: vec![
                ("description".to_string(), desc.to_string()),
                ("device".to_string(), dev.to_string()),
                ("osdevice".to_string(), osdev.to_string()),
            ],
        };
        // 老条目：device 是分区，vhd 在 osdevice
        let old = mk(
            "{e5b5cc52-f82e-11f1-a089-00155d09c400}",
            "Windows [sys1.vhdx]",
            "partition=C:",
            "vhd=[C:]\\vhd\\sys1.vhdx,locate=custom:12000002",
        );
        // 新条目：device 直接是 vhd=
        let new = mk(
            "{c48cbdc9-f84a-11f1-a08b-00155d09c400}",
            "Windows [sys1.vhdx]",
            "vhd=[C:]\\vhd\\sys1.vhdx",
            "vhd=[C:]\\vhd\\sys1.vhdx",
        );
        assert_eq!(
            entry_vhd_key(&old).as_deref(),
            Some("\\vhd\\sys1.vhdx"),
            "osdevice 里的 vhd 必须能取到"
        );
        assert_eq!(entry_vhd_key(&new).as_deref(), Some("\\vhd\\sys1.vhdx"));
        let pairs = duplicate_pairs(&[old.clone(), new.clone()], "");
        assert_eq!(
            pairs,
            vec![(
                "{e5b5cc52-f82e-11f1-a089-00155d09c400}".to_string(),
                "{c48cbdc9-f84a-11f1-a08b-00155d09c400}".to_string()
            )]
        );
        // 默认项优先保留
        let pairs2 = duplicate_pairs(&[old, new], "{c48cbdc9-f84a-11f1-a08b-00155d09c400}");
        assert_eq!(
            pairs2,
            vec![(
                "{c48cbdc9-f84a-11f1-a08b-00155d09c400}".to_string(),
                "{e5b5cc52-f82e-11f1-a089-00155d09c400}".to_string()
            )]
        );
    }

    /// 2026-12-22 现场：VHDX 新系统的休眠恢复项与它的启动项同 `vhd=`，
    /// 被算成「清理重复 1」；点下去会删掉休眠恢复项并让 resumeobject 悬空。
    #[test]
    fn 休眠恢复项不算重复引导() {
        const VHD: &str = "vhd=[C:]\\vhd\\win10ltsc.vhdx";
        let boot = |id: &str| EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: id.to_string(),
            fields: vec![
                ("device".to_string(), VHD.to_string()),
                ("path".to_string(), r"\Windows\system32\winload.exe".to_string()),
            ],
        };
        let resume = EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: "{aca58bf4-fdac-11f1-8dc6-daac5c42fa69}".to_string(),
            fields: vec![
                ("device".to_string(), VHD.to_string()),
                ("path".to_string(), r"\Windows\system32\winresume.exe".to_string()),
            ],
        };
        // 一条启动项 + 它自己的休眠恢复项 —— 不是重复
        assert!(duplicate_pairs(&[boot("A"), resume.clone()], "A").is_empty());
        assert!(duplicate_pairs(&[resume.clone(), boot("A")], "A").is_empty());
        // 两条真启动项才是重复
        assert_eq!(duplicate_pairs(&[boot("A"), boot("B")], "A").len(), 1);
        // “这个 VHD 已经有引导项”也不能认成休眠恢复项，否则会跳过补加菜单
        let key = "\\vhd\\win10ltsc.vhdx";
        assert_eq!(
            vhd_id_in(&[resume, boot("B")], key).as_deref(),
            Some("B"),
            "先出现的休眠恢复项不能被当成已有引导项"
        );
    }

    #[test]
    fn parent_detection_basics() {
        // 路径键：大小写、斜杠、尾部分隔符都归一
        assert_eq!(
            norm_vhd_key(Path::new("D:/vhd/Win11.VHDX")),
            "d:\\vhd\\win11.vhdx"
        );
        assert_eq!(
            norm_vhd_key(Path::new("D:\\vhd\\win11.vhdx\\")),
            "d:\\vhd\\win11.vhdx"
        );
        // 差分盘记父盘常见的几种写法：`.` 段、`\\?\` 长路径前缀，都算同一个盘
        assert_eq!(
            norm_vhd_key(Path::new("D:\\vhd\\.\\win11.vhdx")),
            "d:\\vhd\\win11.vhdx"
        );
        assert_eq!(
            norm_vhd_key(Path::new("\\\\?\\D:\\vhd\\win11.vhdx")),
            "d:\\vhd\\win11.vhdx"
        );
        assert_eq!(
            norm_vhd_key(Path::new("\\??\\D:\\vhd\\win11.vhdx")),
            "d:\\vhd\\win11.vhdx"
        );
        // 空候选、读不出来的盘都不能把父盘误判出来
        assert!(parents_with_children(&[]).is_empty());
        assert!(parents_with_children(&[PathBuf::from("D:\\vhd\\__nope__.vhdx")]).is_empty());
        assert!(parent_of_some_child(Path::new("D:\\vhd\\__nope__.vhdx")).is_none());
    }

    /// 休眠恢复项（winresume）不是启动菜单项，体检不能拿启动项的标准去判它。
    #[test]
    fn non_boot_loader_detected() {
        assert!(is_non_boot_loader("\\Windows\\system32\\winresume.efi"));
        assert!(is_non_boot_loader("\\Windows\\system32\\winresume.exe"));
        assert!(is_non_boot_loader("\\boot\\memtest.exe"));
        assert!(is_non_boot_loader("\\bootmgr"));
        assert!(!is_non_boot_loader("\\EFI\\Microsoft\\Boot\\bootmgfw.efi"));
        assert!(!is_non_boot_loader("\\Windows\\system32\\winload.efi"));
        assert!(!is_non_boot_loader("\\Windows\\system32\\boot\\winload.exe"));
        assert!(!is_non_boot_loader(""));
    }

    /// “盘符不在了”与“文件真被删了”要能分开：前者不该让用户删条目。
    #[test]
    fn drive_exists_splits_letter_vs_file() {
        assert_eq!(drive_letter(Path::new("C:\\vhd\\a.vhdx")), Some('C'));
        assert_eq!(drive_letter(Path::new("d:/vhd/a.vhdx")), Some('D'));
        // UNC 与卷 GUID 路径没有盘符
        assert_eq!(drive_letter(Path::new("\\\\server\\share\\a.vhdx")), None);
        assert_eq!(
            drive_letter(Path::new("\\\\?\\Volume{1111-2222}\\vhd\\a.vhdx")),
            None
        );
        // 系统盘盘符一定在；Q: 在这种测试机上不会有
        assert_eq!(drive_exists(Path::new("C:\\vhd\\a.vhdx")), Some(true));
        assert_eq!(drive_exists(Path::new("Q:\\vhd\\a.vhdx")), Some(false));
        assert_eq!(drive_exists(Path::new("\\\\server\\share\\a.vhdx")), None);
    }

    /// 子盘里记的父盘路径来自“创建它的那个环境”，盘符和目录都可能跟当前不一样；
    /// 只比完整路径会漏掉父子关系，父盘保护会形同虚设（0.6.12 首版的真实漏检）。
    #[test]
    fn parent_lookup_across_drive_and_dir() {
        let mut m: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
        let child = PathBuf::from("C:\\vhd\\win10_V1.vhdx");
        // 子盘里记的是 D:\vhd\win10.vhdx，实际盘躺在 C:\vhd\win10.vhdx
        m.insert(norm_vhd_path("D:\\vhd\\win10.vhdx"), child.clone());
        assert_eq!(
            parent_lookup(&m, Path::new("C:\\vhd\\win10.vhdx")),
            Some(child.clone())
        );
        // 大小写不同也认
        assert_eq!(
            parent_lookup(&m, Path::new("C:\\VHD\\Win10.VHDX")),
            Some(child.clone())
        );
        // 连目录都搬了，文件名唯一时也认
        assert_eq!(
            parent_lookup(&m, Path::new("E:\\备份\\win10.vhdx")),
            Some(child.clone())
        );
        // 文件名不同，绝不能认
        assert_eq!(parent_lookup(&m, Path::new("C:\\vhd\\win11.vhdx")), None);
        // 自己不能当自己的父盘
        assert_eq!(parent_lookup(&m, &child), None);
    }

    /// PE 里差分的两对镜像：记的盘符跟当前看到的不一样，两对都要认出来。
    #[test]
    fn parent_match_two_pairs_in_pe() {
        // 当前看到的是 C:\vhd\，但两对子盘记的父盘都在 D:\vhd\ 下
        let cands = vec![
            PathBuf::from("C:\\vhd\\win10.vhdx"),
            PathBuf::from("C:\\vhd\\win10_V1.vhdx"),
            PathBuf::from("C:\\vhd\\win11.vhdx"),
            PathBuf::from("C:\\vhd\\win11_V1.vhdx"),
        ];
        let recs = vec![
            (
                PathBuf::from("C:\\vhd\\win10_V1.vhdx"),
                PathBuf::from("D:\\vhd\\win10.vhdx"),
            ),
            (
                PathBuf::from("C:\\vhd\\win11_V1.vhdx"),
                PathBuf::from("D:\\vhd\\win11.vhdx"),
            ),
        ];
        let m = match_parents(&cands, &recs);
        assert!(m.contains_key(&norm_vhd_path("C:\\vhd\\win10.vhdx")));
        assert!(m.contains_key(&norm_vhd_path("C:\\vhd\\win11.vhdx")));
        assert!(!m.contains_key(&norm_vhd_path("C:\\vhd\\win10_V1.vhdx")));
        assert!(!m.contains_key(&norm_vhd_path("C:\\vhd\\win11_V1.vhdx")));
    }

    /// 同名父盘候选不止一个、目录又都对不上时不猜：宁可漏保护，也不误拦正常操作。
    #[test]
    fn parent_match_refuses_ambiguous_names() {
        let child = PathBuf::from("C:\\vhd\\win10_V1.vhdx");
        let recs = vec![(child.clone(), PathBuf::from("D:\\a\\win10.vhdx"))];
        let key = |p: &str| norm_vhd_path(p);

        // 只有唯一同名候选：按文件名认（连目录都搬了的情形）
        let cands = vec![PathBuf::from("E:\\y\\win10.vhdx"), child.clone()];
        let m = match_parents(&cands, &recs);
        assert!(m.contains_key(&key("E:\\y\\win10.vhdx")));

        // 两个同名候选、目录名都对不上 → 不猜
        let cands = vec![
            PathBuf::from("E:\\y\\win10.vhdx"),
            PathBuf::from("E:\\z\\win10.vhdx"),
            child.clone(),
        ];
        assert!(match_parents(&cands, &recs).is_empty());

        // 两个同名候选里只有一个目录名对得上 → 认那一个
        let cands = vec![
            PathBuf::from("E:\\z\\win10.vhdx"),
            PathBuf::from("E:\\a\\win10.vhdx"),
            child.clone(),
        ];
        let m = match_parents(&cands, &recs);
        assert!(m.contains_key(&key("E:\\a\\win10.vhdx")));
        assert!(!m.contains_key(&key("E:\\z\\win10.vhdx")));

        // 完整路径一致时优先命中，不看文件名
        let recs2 = vec![(child.clone(), PathBuf::from("E:\\q\\other.vhdx"))];
        let cands = vec![PathBuf::from("E:\\q\\other.vhdx"), child.clone()];
        let m = match_parents(&cands, &recs2);
        assert!(m.contains_key(&key("E:\\q\\other.vhdx")));
    }

    #[test]
    fn locate_custom_id() {
        // 正常 VHD 项：系统补的是 VHD 设备元素类型 12000002
        assert_eq!(
            locate_custom_n("vhd=[C:]\\vhd\\a.vhdx,locate=custom:12000002").as_deref(),
            Some("12000002")
        );
        // 异常项：小编号定位符，health_check 要报出来
        assert_eq!(
            locate_custom_n("vhd=[D:]\\vhd\\win10_V1.vhdx,locate=custom:1").as_deref(),
            Some("1")
        );
        // 没有限定符 / 只有 locate 没 custom 的形态
        assert_eq!(locate_custom_n("vhd=[C:]\\vhd\\a.vhdx"), None);
        assert_eq!(locate_custom_n("locate=\\Windows\\system32\\winload.efi"), None);
        assert_eq!(locate_custom_n("locate=custom:"), None);
    }

    #[test]
    fn alias_detection() {
        // 别名一律按“已在菜单里”处理，避免拿别名去重写 displayorder
        assert!(is_bcd_alias("{current}"));
        assert!(is_bcd_alias("{CURRENT}"));
        assert!(is_bcd_alias("current"));
        assert!(is_bcd_alias("{default}"));
        assert!(is_bcd_alias("{bootmgr}"));
        assert!(!is_bcd_alias("{b331992e-d884-434d-8c1f-a5aa35291b40}"));
        assert!(!is_bcd_alias(""));
    }

    #[test]
    fn strip_locate_suffix() {
        assert_eq!(
            strip_locate("vhd=[D:]\\vhd\\a.vhdx,locate=custom:1"),
            "vhd=[D:]\\vhd\\a.vhdx"
        );
        assert_eq!(
            strip_locate("vhd=[D:]\\vhd\\a.vhdx,locate=custom:12000002"),
            "vhd=[D:]\\vhd\\a.vhdx"
        );
        // 没有限定符、或尾巴不是纯数字，一律原样返回
        assert_eq!(strip_locate("partition=F:"), "partition=F:");
        assert_eq!(
            strip_locate("vhd=[D:]\\a.vhdx,locate=custom:x"),
            "vhd=[D:]\\a.vhdx,locate=custom:x"
        );
        assert_eq!(strip_locate(""), "");
    }

    #[test]
    fn display_order_membership() {
        // 从 bcdedit 输出里解析 displayorder，再判断某条在不在菜单里
        let text = "Windows 启动管理器\r\n--------------------\r\nidentifier              {bootmgr}\r\ndevice                  partition=\\Device\\HarddiskVolume1\r\npath                    \\EFI\\Microsoft\\Boot\\bootmgfw.efi\r\ndescription             Windows Boot Manager\r\ndefault                 {aaa}\r\ndisplayorder            {aaa}\r\n                        {bbb}\r\ntimeout                 30\r\n";
        let entries = parse_details(text);
        let mgr = entries.iter().find(|e| e.is_manager()).expect("应解析出启动管理器");
        let order = mgr.display_order();
        assert_eq!(order, vec!["{aaa}".to_string(), "{bbb}".to_string()]);
        assert!(order.iter().any(|x| x.eq_ignore_ascii_case("{AAA}")));
        assert!(!order.iter().any(|x| x.eq_ignore_ascii_case("{ccc}")));
    }

    #[test]
    fn parse_efi_load_option() {
        let mut b: Vec<u8> = Vec::new();
        b.extend_from_slice(&1u32.to_le_bytes()); // 有效
        let desc: Vec<u16> = "IPASON PD310 1T\0".encode_utf16().collect();
        let mut path: Vec<u8> = Vec::new();
        // HardDrive 节点
        path.extend_from_slice(&[4, 1, 42, 0]);
        path.extend_from_slice(&1u32.to_le_bytes()); // 分区号 1
        path.extend_from_slice(&0x800u64.to_le_bytes()); // 起始
        path.extend_from_slice(&0x10000u64.to_le_bytes()); // 大小
        path.extend_from_slice(&[
            0xed, 0x80, 0xd0, 0x3c, 0xe5, 0x76, 0xf1, 0x11, 0xb9, 0x00, 0x80, 0x6e, 0x6f, 0x6e,
            0x69, 0x63,
        ]);
        path.push(2); // GPT
        path.push(2);
        // FilePath 节点
        let fp: Vec<u16> = "\\EFI\\Microsoft\\Boot\\bootmgfw.efi\0"
            .encode_utf16()
            .collect();
        path.extend_from_slice(&[4, 4, 0, 0]);
        let plen = (4 + fp.len() * 2) as u16;
        let n = path.len();
        path[n - 2..n].copy_from_slice(&plen.to_le_bytes());
        for c in &fp {
            path.extend_from_slice(&c.to_le_bytes());
        }
        // End of path
        path.extend_from_slice(&[0x7f, 0xff, 4, 0]);

        b.extend_from_slice(&(path.len() as u16).to_le_bytes());
        for c in &desc {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&path);

        let e = parse_load_option(&b, 0).expect("应当能解析");
        assert_eq!(e.description, "IPASON PD310 1T");
        assert!(e.active && !e.hidden);
        assert_eq!(e.partition_guid, "3cd080ed-76e5-11f1-b900-806e6f6e6963");
        assert_eq!(e.partition_number, 1);
        assert_eq!(e.file_path, "\\EFI\\Microsoft\\Boot\\bootmgfw.efi");
        assert_eq!(
            norm_guid("{3CD080ED-76E5-11F1-B900-806E6F6E6963}"),
            e.partition_guid
        );
    }

    #[test]
    fn device_volume_forms() {
        assert_eq!(device_volume("partition=C:").as_deref(), Some("C:\\"));
        assert_eq!(device_volume("C:").as_deref(), Some("C:\\"));
        assert_eq!(device_volume("vhd=[C:]\\vhd\\a.vhdx"), None);
        assert_eq!(device_volume("\\Device\\HarddiskVolume3"), None);
        assert!(matches!(
            probe_version("vhd=[C:]\\vhd\\a.vhdx", ""),
            VersionProbe::NeedMount
        ));
    }

    #[test]
    fn family_by_build() {
        let mk = |v: &str| WinInstall {
            letter: 'C',
            version: v.to_string(),
            efi: true,
            bios: true,
        };
        assert_eq!(mk("10.0.26100.1742").family(), "Windows 11");
        assert_eq!(mk("10.0.19045.3803").family(), "Windows 10");
        assert_eq!(mk("").family(), "Windows（版本未知）");
    }

    /// 0.6.56：跨磁盘预警只能在“VHD 盘号 + BCD 盘号都确定且确实不同”时出现。
    #[test]
    fn 跨磁盘引导提示判定() {
        let msg = cross_disk_hint_text(1, &[0]).expect("磁盘不同应提示");
        assert!(msg.contains("磁盘1") && msg.contains("磁盘0"));
        assert!(msg.contains("IDE"));
        // 同盘、BCD 盘未知、VHD 盘未知、没有 BCD 候选都不提示，避免 VHD 原生启动误报。
        assert!(cross_disk_hint_text(0, &[0, 2]).is_none());
        assert!(cross_disk_hint_text(u32::MAX, &[0]).is_none());
        assert!(cross_disk_hint_text(1, &[]).is_none());
    }

    /// 0.6.56：新复制的 VHD 启动项只清理实际存在的 resumeobject/recoverysequence。
    #[test]
    fn 继承恢复引用清理判定() {
        let mk = |fields: Vec<(&str, &str)>| EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: "{new-id}".to_string(),
            fields: fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let e = mk(vec![
            ("device", "vhd=[D:]\\vhd\\a.vhdx"),
            ("resumeobject", "{old-resume}"),
            ("recoverysequence", "{old-re}"),
        ]);
        assert_eq!(
            inherited_recovery_keys(&e),
            vec!["resumeobject", "recoverysequence"]
        );

        let only_resume = mk(vec![("resumeobject", "{old-resume}")]);
        assert_eq!(inherited_recovery_keys(&only_resume), vec!["resumeobject"]);

        let clean = mk(vec![("device", "vhd=[D:]\\vhd\\a.vhdx")]);
        assert!(inherited_recovery_keys(&clean).is_empty());
    }

    /// 7.5 / 0.6.35 回归：即使 `/copy` 文本两次都解析成同一个 GUID，只要复制前后快照
    /// 差集不同，就必须分别选定新条目，不能拿输出文本覆盖真实差集。
    #[test]
    fn 复制id以快照差集为准() {
        let parsed = "{same-text-guid}";
        let before1: Vec<String> = vec!["{old}".to_string()];
        let after1 = vec!["{old}".to_string(), "{new-a}".to_string()];
        let id1 = choose_copied_id(parsed, "{current}", &before1, &after1).unwrap();
        assert_eq!(id1, "{new-a}");

        let before2 = after1.clone();
        let after2 = vec![
            "{old}".to_string(),
            "{new-a}".to_string(),
            "{new-b}".to_string(),
        ];
        let id2 = choose_copied_id(parsed, "{current}", &before2, &after2).unwrap();
        assert_eq!(id2, "{new-b}");
        assert_ne!(id1, id2);

        // 差集为 0 或多条时必须中止；快照为空时才退回 /copy 文本。
        assert!(choose_copied_id(parsed, "{current}", &before1, &before1).is_err());
        let many = vec![
            "{old}".to_string(),
            "{new-a}".to_string(),
            "{new-b}".to_string(),
        ];
        assert!(choose_copied_id(parsed, "{current}", &before1, &many).is_err());
        assert_eq!(
            choose_copied_id(parsed, "{current}", &[], &[]).unwrap(),
            parsed
        );
    }

    /// 7.5 / 0.6.36 回归：`/copy` 输出前面的花括号噪声不能被当成合法 GUID。
    #[test]
    fn 复制输出花括号噪声不合法() {
        let noise = "复制完成 {未知对象}，标识符 {6fffb4dd-fce5-11f1-92ee-a677e5f9a87d}";
        let first = extract_guid(noise).expect("至少能取到第一个花括号段");
        assert!(!is_guid(&first));
        // copy_entry 先取首段再做形状校验；噪声场景必须在校验处失败，不能继续 /set。
        assert!(extract_guid("没有花括号").is_none());
    }

    /// 7.5 / 0.6.38 回归：离线 BCD 没有 `{current}` 时，模板选择必须落到真实加载器，
    /// 且优先 winload，其次普通 partition 设备项。
    #[test]
    fn 离线模板选择不依赖current别名() {
        let entry = |id: &str, device: &str, path: Option<&str>| Entry {
            id: id.to_string(),
            description: String::new(),
            device: device.to_string(),
            path: path.map(str::to_string),
        };
        let entries = vec![
            entry("{bootmgr}", "partition=X:", None),
            entry("{real-loader}", "partition=C:", Some("\\Windows\\system32\\winload.exe")),
            entry("{other}", "partition=D:", None),
        ];
        assert_eq!(
            pick_loader_template_from(&entries).unwrap(),
            "{real-loader}"
        );

        let fallback = vec![
            entry("{bootmgr}", "bootmgr", None),
            entry("{partition-loader}", "partition=D:", None),
        ];
        assert_eq!(
            pick_loader_template_from(&fallback).unwrap(),
            "{partition-loader}"
        );
        assert!(pick_loader_template_from(&[entry("{mgr}", "bootmgr", None)]).is_err());
    }

    /// 7.4：只有最终按 BIOS 兜底的理由才提示；明确判成 BIOS/UEFI 不制造噪声。
    #[test]
    fn efi兜底告警判定() {
        assert!(efi_fallback_warning("固件类型问不到，按 BIOS 处理").is_some());
        assert!(efi_fallback_warning("固件是 BIOS").is_none());
        assert!(efi_fallback_warning("扫描到 EFI 系统分区（ESP），按 UEFI 处理").is_none());
    }
}
/// bcdboot 命令行：`/f` 必须跟 `/s` 一起出现，否则 bcdboot 只打印帮助并失败。
#[cfg(test)]
mod bcdboot_args_tests {
    use super::*;

    #[test]
    fn 没有目标分区时不带f开关() {
        let a = bcdboot_args(r"W:\Windows", None, false);
        assert_eq!(a, vec![r"W:\Windows", "/l", "zh-cn"]);
        assert!(!a.iter().any(|x| x == "/f"), "单独 /f 会被 bcdboot 拒绝：{a:?}");
        assert!(!a.iter().any(|x| x == "/s"));
    }

    #[test]
    fn 有目标分区时带s和f() {
        let a = bcdboot_args(r"W:\Windows", Some('C'), false);
        assert_eq!(a, vec![r"W:\Windows", "/s", "C:", "/f", "BIOS", "/l", "zh-cn"]);
        let b = bcdboot_args(r"W:\Windows", Some('S'), true);
        assert_eq!(b, vec![r"W:\Windows", "/s", "S:", "/f", "UEFI", "/l", "zh-cn"]);
    }

    #[test]
    fn 有f就一定有s() {
        for target in [None, Some('C')] {
            for uefi in [false, true] {
                let a = bcdboot_args(r"X:\Windows", target, uefi);
                let has_f = a.iter().any(|x| x == "/f");
                let has_s = a.iter().any(|x| x == "/s");
                assert_eq!(has_f, has_s, "target={target:?} uefi={uefi}：{a:?}");
            }
        }
    }
}

#[cfg(test)]
mod same_vhd_tests {
    use super::*;

    fn entry(id: &str, dev: &str) -> EntryDetail {
        EntryDetail {
            kind: "Windows 启动加载器".to_string(),
            id: id.to_string(),
            fields: vec![
                ("device".to_string(), dev.to_string()),
                ("osdevice".to_string(), dev.to_string()),
            ],
        }
    }

    fn want() -> String {
        device_vhd_key(r"vhd=[D:]\vhd\win10.vhdx").unwrap()
    }

    /// 现场形态：bcdboot 留一条 + 新建一条，都指向同一个 win10.vhdx。
    #[test]
    fn 同一vhd两条要删一条() {
        let v = vec![
            entry("{f9bcb1aa-f9bc-11f1-a57c-d95b90eed62f}", r"vhd=[D:]\vhd\win10.vhdx"),
            entry("{bc4b91ab-f9bc-11f1-a57c-d95b90eed62f}", "partition=C:"),
            entry("{fa0c20da-f9bc-11f1-a57c-d95b90eed62f}", r"vhd=[D:]\vhd\win10.vhdx"),
        ];
        let extra = extra_same_vhd(&v, &want(), "{f9bcb1aa-f9bc-11f1-a57c-d95b90eed62f}");
        assert_eq!(extra, vec!["{fa0c20da-f9bc-11f1-a57c-d95b90eed62f}".to_string()]);
    }

    /// 默认项不在其中时，留列表里第一条（bcdboot 刚建的那条）。
    #[test]
    fn 没有默认项就留第一条() {
        let v = vec![
            entry("{aaaaaaaa-0000-0000-0000-000000000001}", r"vhd=[D:]\vhd\win10.vhdx"),
            entry("{aaaaaaaa-0000-0000-0000-000000000002}", r"vhd=[D:]\vhd\win10.vhdx"),
            entry("{aaaaaaaa-0000-0000-0000-000000000003}", r"vhd=[D:]\vhd\win10.vhdx"),
        ];
        let extra = extra_same_vhd(&v, &want(), "{bbbbbbbb-0000-0000-0000-000000000000}");
        assert_eq!(extra.len(), 2);
        assert_eq!(extra[0], "{aaaaaaaa-0000-0000-0000-000000000002}");
        assert_eq!(extra[1], "{aaaaaaaa-0000-0000-0000-000000000003}");
    }

    /// 只有一条、或指向别的 VHD 的，一律不动。
    #[test]
    fn 只有一条或其他vhd不删() {
        let one = vec![entry("{a}", r"vhd=[D:]\vhd\win10.vhdx")];
        assert!(extra_same_vhd(&one, &want(), "").is_empty());
        let other = vec![
            entry("{a}", r"vhd=[D:]\vhd\win10.vhdx"),
            entry("{b}", r"vhd=[D:]\vhd\sys1.vhdx"),
        ];
        assert!(extra_same_vhd(&other, &want(), "{a}").is_empty());
        // want 为空（路径解析失败）时宁可不删
        assert!(extra_same_vhd(&other, "", "{a}").is_empty());
    }

    /// device 写成小写盘符 / 带 [ ] 的形态也要认出来。
    #[test]
    fn 写法差异也认作同一vhd() {
        let v = vec![
            entry("{a}", r"vhd=[D:]\vhd\win10.vhdx"),
            entry("{b}", r"vhd=[d:]\VHD\WIN10.VHDX"),
        ];
        assert_eq!(extra_same_vhd(&v, &want(), "{a}"), vec!["{b}".to_string()]);
    }
}

#[cfg(test)]
mod menu_name_tests {
    use super::*;

    #[test]
    fn 基本写法() {
        assert_eq!(
            vhd_menu_name("Windows", Path::new(r"D:\vhd\win11.vhdx")),
            "Windows VHDX [win11.vhdx]"
        );
        assert_eq!(
            vhd_menu_name("Windows", Path::new(r"D:\vhd\win10.vhd")),
            "Windows VHD [win10.vhd]"
        );
    }

    #[test]
    fn 旧写法里的文件名段被换掉() {
        assert_eq!(
            vhd_menu_name("Windows 10 [win10.vhdx]", Path::new(r"D:\vhd\win11.vhdx")),
            "Windows 10 VHDX [win11.vhdx]"
        );
    }

    #[test]
    fn 已有标记不重复叠加() {
        assert_eq!(
            vhd_menu_name("Windows 10 VHDX [a.vhdx]", Path::new(r"D:\vhd\b.vhdx")),
            "Windows 10 VHDX [b.vhdx]"
        );
        assert_eq!(
            vhd_menu_name("Windows 11 VHD", Path::new(r"D:\vhd\b.vhdx")),
            "Windows 11 VHDX [b.vhdx]"
        );
        assert_eq!(
            vhd_menu_name("Windows 10 vhdx", Path::new(r"D:\vhd\b.vhdx")),
            "Windows 10 VHDX [b.vhdx]"
        );
    }

    #[test]
    fn 空名字与中文名() {
        assert_eq!(
            vhd_menu_name("", Path::new(r"D:\vhd\a.vhdx")),
            "Windows VHDX [a.vhdx]"
        );
        assert_eq!(
            vhd_menu_name("我的Win11", Path::new(r"D:\vhd\a.vhdx")),
            "我的Win11 VHDX [a.vhdx]"
        );
    }

    #[test]
    fn 版本名取出系统简称() {
        assert_eq!(windows_short_name("Windows 10 企业版 2016 长期服务版"), "Windows 10");
        assert_eq!(windows_short_name("Windows 11 Pro"), "Windows 11");
        assert_eq!(windows_short_name("Windows 7 旗舰版"), "Windows 7");
        assert_eq!(windows_short_name("Windows Server 2019"), "Windows Server");
        assert_eq!(windows_short_name("Microsoft Windows 11 Home"), "Windows 11");
        assert_eq!(windows_short_name("乱七八糟"), "Windows");
        assert_eq!(windows_short_name(""), "Windows");
    }

    #[test]
    fn 扩展名不认识时按vhd() {
        assert_eq!(
            vhd_menu_name("Windows", Path::new(r"D:\vhd\a.bin")),
            "Windows VHD [a.bin]"
        );
    }
}

#[cfg(test)]
mod error_text_tests {
    use super::*;

    /// 0.6.25：Failed / Run 的 Display 不再硬挂「bcdedit 返回失败」，
    /// 免得磁盘空间不够、目标文件已存在这类错误被套上 bcdedit 的帽子。
    #[test]
    fn 报错不再硬挂bcdedit前缀() {
        let e = Error::Failed("W: 只剩 11.99 GB 可用".to_string());
        assert_eq!(e.to_string(), "W: 只剩 11.99 GB 可用");
        let e = Error::Run("系统找不到指定的文件。".to_string());
        assert_eq!(e.to_string(), "系统找不到指定的文件。");
        let e = Error::Tool("目标文件已存在：E:\\vhd\\a.vhdx".to_string());
        assert_eq!(e.to_string(), "目标文件已存在：E:\\vhd\\a.vhdx");
        let e = Error::NotAdmin;
        assert_eq!(e.to_string(), "需要管理员权限");
    }
}