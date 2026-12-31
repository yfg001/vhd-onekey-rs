//! vhd-core —— VHD/VHDX 操作核心。
//!
//! 分层：
//!   * `diskpart` 负责真正动磁盘（创建 / 差分 / 合并 / 挂载 / 分区 / 格式化）
//!   * `win`      负责只读校验（管理员、卷文件系统、剩余空间、OEM 编码解码）
//!
//! 上层（CLI / GUI）只跟本模块的公开函数打交道，不直接碰外部进程。

pub mod integrity;
pub mod obf;
pub mod obf_data;
pub mod pagefile;
pub mod win;
mod diskpart;

use std::fmt;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- 错误

#[derive(Debug)]
pub enum Error {
    NotAdmin,
    AlreadyExists(PathBuf),
    NotFound(PathBuf),
    BadInput(String),
    Volume(String),
    Diskpart(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotAdmin => write!(f, "需要管理员权限：请右键以管理员身份运行"),
            Error::AlreadyExists(p) => write!(f, "目标文件已存在：{}", p.display()),
            Error::NotFound(p) => write!(f, "找不到文件：{}", p.display()),
            Error::BadInput(m) => write!(f, "参数不合法：{m}"),
            Error::Volume(m) => write!(f, "卷检查失败：{m}"),
            Error::Diskpart(m) => write!(f, "磁盘操作失败：\n{m}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------- 基本类型

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Vhd,
    Vhdx,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Vhd => "vhd",
            Format::Vhdx => "vhdx",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::Vhd => "VHD",
            Format::Vhdx => "VHDX",
        }
    }

    /// 按扩展名推断格式；不认识的返回 None。
    pub fn from_path(path: &Path) -> Option<Format> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "vhd" => Some(Format::Vhd),
            "vhdx" => Some(Format::Vhdx),
            _ => None,
        }
    }
}

/// 一次“新建磁盘”的完整意图描述。
#[derive(Clone, Debug)]
pub struct NewDisk {
    pub path: PathBuf,
    pub size_mb: u64,
    /// 动态扩展（true）或固定大小（false）
    pub expandable: bool,
    pub format: Format,
    /// 创建后是否顺带建分区、格式化、分配盘符
    pub prep_partition: bool,
    /// 盘符，例如 'W'；None 表示不分配
    pub letter: Option<char>,
    pub label: String,
}

impl NewDisk {
    pub fn new(path: impl Into<PathBuf>, size_mb: u64) -> Self {
        let path = path.into();
        let format = Format::from_path(&path).unwrap_or(Format::Vhdx);
        Self {
            path,
            size_mb,
            expandable: true,
            format,
            prep_partition: true,
            letter: None,
            label: "VHDSYS".to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Precheck {
    pub volume: win::VolumeInfo,
    pub fs_ok: bool,
    pub free_ok: bool,
}

impl Precheck {
    pub fn summary(&self) -> String {
        format!(
            "卷 {} 文件系统 {}，可用 {:.1} GB / 共 {:.1} GB",
            self.volume.root,
            self.volume.fs_name,
            self.volume.free_bytes as f64 / 1024f64.powi(3),
            self.volume.total_bytes as f64 / 1024f64.powi(3)
        )
    }
}

// ---------------------------------------------------------------- 校验

pub fn is_admin() -> bool {
    win::is_admin()
}

pub fn ensure_admin() -> Result<()> {
    if win::is_admin() {
        Ok(())
    } else {
        Err(Error::NotAdmin)
    }
}

// ------------------------------------------------------- 受保护盘符（审查报告 R-03）

/// 受保护的盘符：**默认包含当前系统盘 `SystemDrive`，外加本机约定的 `F`**。
///
/// 历史遗留：v21 起 `existing_drives()` 去掉了 F 盘排除，但 README 仍写着“不放行 F 盘”，
/// 文档与代码对不上。0.6.35 改为显式的一份保护表：
///
/// * 默认：`SystemDrive` + `F`
/// * 覆盖：环境变量 `VHD1K_PROTECT_DRIVES`，逗号/空格分隔，例如 `VHD1K_PROTECT_DRIVES=F,G`
///   （**一旦设置就完全替代默认值**，想保留系统盘要自己写进去）
pub fn protected_letters() -> Vec<char> {
    let mut v: Vec<char> = Vec::new();
    match std::env::var("VHD1K_PROTECT_DRIVES") {
        Ok(s) => {
            for c in s.chars().filter(|c| c.is_ascii_alphabetic()) {
                v.push(c.to_ascii_uppercase());
            }
        }
        Err(_) => {
            if let Some(c) = win::system_drive() {
                v.push(c);
            }
            v.push('F');
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// 该盘符是否受保护。
pub fn is_protected(letter: char) -> bool {
    let l = letter.to_ascii_uppercase();
    protected_letters().contains(&l)
}

/// 破坏性操作入口的统一校验：目标落在受保护盘符上就拒绝。
pub fn guard_letter(letter: char, action: &str) -> Result<()> {
    let l = letter.to_ascii_uppercase();
    if is_protected(l) {
        let list = protected_letters()
            .iter()
            .map(|c| format!("{c}:"))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::BadInput(format!(
            "{l}: 是受保护盘符（当前保护表：{list}），{action}已拒绝。\n\
             保护表默认是「系统盘 + F」，可用环境变量 VHD1K_PROTECT_DRIVES 覆盖\
             （例如 VHD1K_PROTECT_DRIVES=G）。"
        )));
    }
    Ok(())
}

/// 事前检查：NTFS、剩余空间是否够、目录是否存在。
/// 原版工具只在界面上写了“限 NTFS 分区且不是压缩目录”，实际只做很弱的校验。
pub fn precheck(path: &Path, size_mb: u64) -> Result<Precheck> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::BadInput("路径里没有父目录".into()))?;
    let root = win::volume_root(path)
        .ok_or_else(|| Error::BadInput("只支持本地盘符路径，不支持 UNC/网络路径".into()))?;

    // R-03：任何“在这里建/写 VHD”的入口都先过保护表（系统盘 + F 默认拒绝）。
    // 必须放在 exists()/volume_info() 之前 —— 受保护的盘连“看一眼”都不该发生。
    if let Some(c) = root.chars().next() {
        guard_letter(c, "在该盘写入虚拟磁盘")?;
    }
    if !parent.exists() {
        return Err(Error::NotFound(parent.to_path_buf()));
    }
    let volume = win::volume_info(&root).ok_or_else(|| Error::Volume(format!("无法读取卷信息：{root}")))?;

    let fs_ok = volume.fs_name.eq_ignore_ascii_case("NTFS");
    let need = size_mb.saturating_mul(1024 * 1024);
    let free_ok = volume.free_bytes >= need;

    Ok(Precheck {
        volume,
        fs_ok,
        free_ok,
    })
}

// ---------------------------------------------------------------- 创建

/// 创建虚拟磁盘；`prep_partition` 为真时顺带建分区、格式化、分配盘符，并保持挂载。
pub fn create_disk(disk: &NewDisk, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    if disk.path.exists() {
        return Err(Error::AlreadyExists(disk.path.clone()));
    }
    // diskpart 的 create vdisk 不会自动建目录，父目录不存在会报“找不到文件”
    if let Some(parent) = disk.path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::Volume(format!("创建目录 {} 失败：{e}", parent.display()))
            })?;
        }
    }
    let pre = precheck(&disk.path, disk.size_mb)?;
    if !pre.fs_ok {
        return Err(Error::Volume(format!(
            "{} 不是 NTFS，VHD 启动要求宿主分区为 NTFS",
            pre.volume.root
        )));
    }
    if !pre.free_ok {
        return Err(Error::Volume(format!(
            "{} 剩余空间不足，需要约 {:.1} GB",
            pre.volume.root,
            disk.size_mb as f64 / 1024.0
        )));
    }

    // 盘符冲突早拦（2026-12-17 14:13 现场）：另一个还挂着的 VHD 占着同一个字母时，
    // diskpart 的 assign 会报「指定的驱动器号对于分配不可用」；那时盘已经建好、也格式化完了，
    // 用户只看到“失败”，却在后面照旧拿这个盘符装系统，结果装进了占着它的那个旧盘。
    if disk.prep_partition {
        if let Some(l) = disk.letter {
            let root = format!("{l}:\\");
            if let Some(v) = win::volume_info(&root) {
                let free = v.free_bytes as f64 / 1024f64.powi(3);
                return Err(Error::Volume(format!(
                    "盘符 {l}: 已经被占用（{root} 上已有卷：{}，可用 {free:.2} GB），\
                     多半是上一个 VHD 还挂在那儿。请换一个盘符（例 {}:）后再建，\
                     或先到「挂载/空间」把占用的那个卸载。",
                    if v.fs_name.is_empty() {
                        "未格式化"
                    } else {
                        v.fs_name.as_str()
                    },
                    suggestion_letter().unwrap_or('Y')
                )));
            }
        }
    }

    let quoted = quote(&disk.path);
    let kind = if disk.expandable { "expandable" } else { "fixed" };
    let mut script = String::new();
    script.push_str(&format!(
        "create vdisk file={quoted} maximum={} type={kind}\n",
        disk.size_mb
    ));
    script.push_str(&format!("select vdisk file={quoted}\n"));

    if disk.prep_partition {
        script.push_str("attach vdisk\n");
        if !win::is_uefi() {
            // BIOS 引导靠“活动分区”上的引导扇区：分区表必须是 MBR、分区要置 active，
            // 否则 bcdboot /f BIOS + bootsect 写下去也起不来。UEFI 路径保持原样。
            script.push_str("convert mbr\n");
        }
        script.push_str("create partition primary\n");
        script.push_str("format fs=ntfs quick label=\"");
        script.push_str(&sanitize_label(&disk.label));
        script.push_str("\"\n");
        if !win::is_uefi() {
            script.push_str("active\n");
        }
        if let Some(l) = disk.letter {
            script.push_str(&format!("assign letter={l}\n"));
        }
    }

    let out = diskpart::run(&script).map_err(|m| {
        // 早拦挡不住的情况（盘符在 precheck 之后才被别人抢走）：把 diskpart 的原话翻成人话，
        // 并且说清「文件已经建好并格式化，只是没拿到盘符」，别让用户以为整个盘白建了。
        if m.contains("驱动器号") {
            let l = disk.letter.map(|c| format!("{c}:")).unwrap_or_default();
            Error::Volume(format!(
                "盘符 {l} 分配失败（diskpart 原话：指定的驱动器号对于分配不可用）。\
                 这个虚拟磁盘文件已经建好并格式化，只是没拿到盘符——\
                 多半被另一个还挂着的 VHD 占了。请换一个盘符重试，\
                 或先到「挂载/空间」把占用的那个卸载。"
            ))
        } else {
            Error::Diskpart(m)
        }
    })?;
    log.push(out);

    // 2026-12-17 14:14 现场：建好 12 GB 的 VHDX 后，PE 里立刻弹 Windows 自己的
    // 「使用驱动器 G: 中的光盘之前需要将其格式化。是否要将其格式化？」。
    // 那是资源管理器在新卷刚拿到盘符、文件系统还没上线时刷新图标触发的 shell 提示，
    // 不是本工具报错。这里在 assign 之后回读一次卷，把「卷到底好不好」写进日志，
    // 用户对一眼就知道该点「取消」而不是「格式化磁盘」。
    if disk.prep_partition {
        if let Some(l) = disk.letter {
            let root = format!("{l}:\\");
            let mut info = win::volume_info(&root);
            for _ in 0..12 {
                if info.as_ref().is_some_and(|v| !v.fs_name.is_empty()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
                info = win::volume_info(&root);
            }
            match info {
                Some(v) if !v.fs_name.is_empty() => log.push(format!(
                    "[卷] {l}: 已就绪：{}，可用 {:.2} GB（共 {:.2} GB）",
                    v.fs_name,
                    v.free_bytes as f64 / 1024f64.powi(3),
                    v.total_bytes as f64 / 1024f64.powi(3)
                )),
                _ => log.push(format!(
                    "[警告] {l}: 盘符已分配，但文件系统还没上线（卷在枚举中）。\
                     此时资源管理器可能弹「使用驱动器 {l}: 中的光盘之前需要将其格式化」——\
                     点「取消」即可，不是工具出错，稍后点「挂载/刷新」再看"
                )),
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- 差分

/// 7.6：父盘读写预检查失败时，按 Win32 错误码给出可操作说明。
///
/// 这个打开检查只是“尽力而为”：只读挂载的父盘被拒属于预期，是否真的能创建差分最终
/// 仍由 diskpart 判定。因此这里不改变“不在这里拦截 diskpart”的口径，只把常见错误说清楚。
fn parent_open_hint(raw_os_error: Option<i32>) -> &'static str {
    match raw_os_error {
        // 32 = ERROR_SHARING_VIOLATION，33 = ERROR_LOCK_VIOLATION
        Some(32) | Some(33) => {
            "父盘正在被占用（共享/锁定冲突），且已尝试自动卸载仍未释放：它很可能正被当前系统引导。\
             Windows 不允许在运行态从引导中的父盘派生差分，请换到 WinPE 或未使用该盘的系统里操作。"
        }
        // 5 = ERROR_ACCESS_DENIED：只读卷/文件、权限不足或安全软件拦截都可能落到这里。
        Some(5) => {
            "没有权限以读写方式打开父盘：请确认当前为管理员、文件或所在卷不是只读状态，\
             且未被安全软件拦截；只读挂载的父盘被拒属预期，最终仍以 diskpart 判定为准。"
        }
        _ => "父盘无法以读写方式打开（原因未知），请确认文件未被其它程序锁住；后续 diskpart 会再判定一次。",
    }
}

/// 创建差分（子）磁盘。父/子必须同目录，这是 VHD 格式的硬性要求。
pub fn create_diff(parent: &Path, child: &Path, letter: Option<char>, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    if !parent.exists() {
        return Err(Error::NotFound(parent.to_path_buf()));
    }
    if child.exists() {
        return Err(Error::AlreadyExists(child.to_path_buf()));
    }
    // VHD 规范要求差分盘与父盘同目录（父盘路径按相对路径记录）；VHDX 支持绝对路径，
    // 不要求同目录。另外 Windows 路径大小写、结尾反斜杠都不敏感，比较前统一规范化，
    // 否则 `D:\VHD\x.vhd` 和 `d:\vhd\y.vhd` 会被误判成不同目录。
    let is_vhdx = child
        .extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("vhdx"));
    if !is_vhdx {
        let norm = |p: Option<&Path>| {
            p.map_or_default(|p| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase())
        };
        if norm(parent.parent()) != norm(child.parent()) {
            return Err(Error::BadInput(
                "VHD 格式要求父盘与子盘在同一目录（VHDX 无此限制）".into(),
            ));
        }
    }

    // 父盘若处于挂载状态，VDS 会独占持有文件，导致 create vdisk parent= 直接失败，
    // 所以先静默卸载父盘（没挂载时这一步只是报个错，忽略即可）。
    try_detach_quietly(parent, log);

    // 卸载之后再判断是否真被占用：正规的“已挂载”情形上面已经处理掉了，
    // 走到这里还打不开，基本就是“正从这个 VHD 引导”这种硬占用。
    if let Err(e) = std::fs::OpenOptions::new().read(true).write(true).open(parent) {
        let hint = parent_open_hint(e.raw_os_error());
        return Err(Error::Volume(format!("{hint}（{}）", parent.display())));
    }

    let mut script = format!(
        "create vdisk file={} parent={}\n",
        quote(child),
        quote(parent)
    );
    script.push_str(&format!("select vdisk file={}\n", quote(child)));
    script.push_str("attach vdisk\n");

    let out = diskpart::run(&script).map_err(Error::Diskpart)?;
    log.push(out);
    match letter {
        Some(l) => {
            assign_letter(child, l, log)?;
            log.push(format!(
                "[提示] 子盘仍挂在 {l}: 上。要让虚拟机/引导从它启动，先在宿主机把它分离\
                 （vhd1k detach {}），否则文件被占用，bootmgr 打不开会直接退回引导菜单。",
                child.display()
            ));
        }
        None => {
            // 不分配盘符就立刻卸载：宿主机长期挂着差分盘，会让虚拟机里的 bootmgr
            // 打不开这个文件，表现就是“选差分项一闪退回引导菜单”。
            try_detach_quietly(child, log);
            log.push("[完成] 子盘已卸载（需要时再用 attach 挂上来）".to_string());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- 合并

/// 把差分盘合并回父盘（depth 层）。
pub fn merge(child: &Path, depth: u32, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    if !child.exists() {
        return Err(Error::NotFound(child.to_path_buf()));
    }
    if depth == 0 {
        return Err(Error::BadInput("depth 至少为 1".into()));
    }
    let script = format!(
        "select vdisk file={}\nmerge vdisk depth={}\n",
        quote(child),
        depth
    );
    // 合并要求子盘没有被挂载，先静默卸载一次。
    try_detach_quietly(child, log);
    let out = diskpart::run(&script).map_err(Error::Diskpart)?;
    log.push(out);

    // diskpart 大多数版本会自动删掉子盘文件，但个别版本只把差异写回父盘、把子盘留下。
    // 残留的子盘若被误挂/误引导，会出现“改了半天没效果”的怪现象，所以这里显式清理。
    if child.exists() {
        // 先确保没有句柄占着，再删。
        try_detach_quietly(child, log);
        match std::fs::remove_file(child) {
            Ok(()) => log.push(format!("[清理] 已删除合并后的子盘 {}", child.display())),
            Err(e) => log.push(format!(
                "[警告] 子盘 {} 仍存在且删除失败：{e}。请手动确认后再删，避免它被误用。",
                child.display()
            )),
        }
    }
    Ok(())
}

/// 尽力卸载一次；本来就是“没挂载”的状态时，diskpart 会报错，这里直接忽略。
fn try_detach_quietly(path: &Path, log: &mut Vec<String>) {
    let script = format!("select vdisk file={}\ndetach vdisk\n", quote(path));
    match diskpart::run(&script) {
        Ok(out) => {
            log.push(format!("[预处理] 已卸载 {}", path.display()));
            log.push(out);
        }
        Err(_) => log.push(format!("[预处理] {} 未挂载或无法卸载，继续", path.display())),
    }
}

// ---------------------------------------------------------------- 压缩

/// 文件在磁盘上的“真实占用”字节数。
///
/// 不能用 `metadata().len()`：动态 VHDX 的空闲区间是稀疏的，逻辑大小会报最大容量
/// （见过 40GiB 的盘报 42.95GB），压缩前后的数字会完全失真。这里走
/// `GetCompressedFileSizeW`，它返回实际分配字节数，对稀疏/压缩文件都准确。
pub fn file_size(path: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut high: u32 = 0;
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
    if low == u32::MAX && high == u32::MAX {
        // 调用失败时退回逻辑大小，至少给个数字
        return std::fs::metadata(path).map_or(0, |m| m.len());
    }
    ((high as u64) << 32) | low as u64
}

/// 读取“挂载时是否把动态盘撑满”的开关。
/// `Some(true)` = 会撑满（就是它导致装完系统后文件变满），`None` = 没配置（默认不撑满）。
/// 取值：1 = 挂载就撑满；0 / 4 = 不撑满（4 是本工具写入的标准值）。
pub fn expand_on_mount() -> Option<bool> {
    // 0.6.35（审查报告 R-05）：直接读注册表，不再解析 `reg query` 的本地化输出。
    // 旧写法按 `split_whitespace().last()` 取值，中文/精简 PE 的 `reg.exe` 输出一变就
    // 解析不出来，上层 `!= Some(false)` 于是每次都重写一遍注册表。
    let v = win::reg_get_dword(
        r"SYSTEM\CurrentControlSet\Services\FsDepends\Parameters",
        "VirtualDiskExpandOnMount",
    )?;
    // 只有 1 才是“挂载即撑满”；0 与 4 都是不撑满（4 是本工具写入口径）
    Some(v == 1)
}

/// 设置“挂载时是否把动态盘撑满”。
///
/// 设成 `false`（值 4）是**推荐状态**：动态盘只在真正写入时增长，
/// 不会因为挂载/引导就吃掉等同最大容量的物理空间。
pub fn set_expand_on_mount(enable: bool, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    // 1 = 挂载即撑满；4 = 不撑满（用户确认的标准写法，0 也等效但统一用 4）
    let v = if enable { "1" } else { "4" };
    let ok = run_tool(
        "reg",
        &[
            "add",
            r"HKLM\SYSTEM\CurrentControlSet\Services\FsDepends\Parameters",
            "/v",
            "VirtualDiskExpandOnMount",
            "/t",
            "REG_DWORD",
            "/d",
            v,
            "/f",
        ],
        log,
    );
    if !ok {
        return Err(Error::Volume(
            "写入 FsDepends\\Parameters 失败，请确认以管理员运行".into(),
        ));
    }
    log.push(if enable {
        "已设为 1：挂载时会把动态盘撑满到最大容量（不推荐，仅排障用）".into()
    } else {
        "已设为 4：挂载时不再撑满动态盘（推荐）".into()
    });
    Ok(())
}

/// 压缩动态盘的物理占用，返回（压缩前, 压缩后）字节数。
///
/// VHDX 是“按块分配”的，被写入过的块即使内容后来被删除（NTFS 只是标记空闲），
/// 文件也不会自己变小；只有 guest 发出 TRIM/UNMAP 才有机会收回，而 diskpart 挂载、
/// Hyper-V IDE 通道都不转发 TRIM。所以必须显式压缩：
/// `attach vdisk readonly` -> `compact vdisk` -> `detach vdisk`。
///
/// 想让效果最大化，先在 guest 里 `defrag <盘>: /X`（把空块聚拢）再压缩。
pub fn compact(path: &Path, log: &mut Vec<String>) -> Result<(u64, u64)> {
    ensure_admin()?;
    if !path.exists() {
        return Err(Error::NotFound(path.to_path_buf()));
    }
    let before = file_size(path);
    // 有挂载（有盘符/被系统持有）时 readonly 附加会失败，先静默卸载。
    try_detach_quietly(path, log);
    let script = format!(
        "select vdisk file={}\nattach vdisk readonly\ncompact vdisk\ndetach vdisk\n",
        quote(path)
    );
    let out = diskpart::run(&script).map_err(Error::Diskpart)?;
    log.push(out);
    let after = file_size(path);
    Ok((before, after))
}

/// 装完系统后的一键瘦身，减少 VHD 后续增长。
///
/// 依据：动态 VHDX 的增长主要来自 hiberfil.sys（约内存大小）、pagefile.sys（默认按内存
/// 自适应）、系统还原点、预留存储。这四样占了系统盘增量的大头，关掉/限死之后
/// 系统盘基本只在装软件时才增长。
#[derive(Clone, Debug)]
pub struct TuneReport {
    /// 页面文件最终落到的盘符
    pub pf_letter: char,
    /// 页面文件初始值（MB）
    pub pf_min: u32,
    /// 页面文件最大值（MB）
    pub pf_max: u32,
    /// 未能生效的非关键项（关键项失败会直接返回 Err）
    pub failed: Vec<&'static str>,
}

/// 在线瘦身。只作用于**当前运行**的系统：`sys_letter` 必须是当前系统盘（`%SystemDrive%`），
/// 传别的盘符直接拒绝——`tune()` 改的是当前系统的注册表与 `powercfg`，盘符传错等于
/// “以为给 A 系统瘦身，实际动的是 B 的系统”。
///
/// 页面文件与离线 `tune_offline()` 同一口径：优先放到非系统卷，放不了才留在系统卷并明确告警
/// （0.6.53：避免把 pagefile 写进 VHD 自己的卷）。
pub fn tune(sys_letter: char, log: &mut Vec<String>) -> Result<TuneReport> {
    let sys_letter = sys_letter.to_ascii_uppercase();
    ensure_admin()?;
    // R-03 的保护表默认含“系统盘”，但在线瘦身本来就要改当前系统，不能套用
    // “受保护盘符一律拒绝”；改成要求「传进来的盘符 == 当前系统盘」。
    // 页面文件的写入卷另由 `guard_letter(pf_letter)` 把关（回退到系统卷时豁免）。
    if let Some(real) = win::system_drive() {
        if real != sys_letter {
            return Err(Error::Volume(format!(
                "在线瘦身只能作用于当前运行的系统：当前系统盘是 {real}:，不是 {sys_letter}:。\
                 要给别的系统瘦身，请先进那个系统再运行，或用安装流程里的离线瘦身。"
            )));
        }
    }
    let mut failed = Vec::new();

    // 1) 关休眠：省掉与内存等大的 hiberfil.sys
    if !run_tool("powercfg", &["/h", "off"], log) {
        failed.push("关闭休眠");
    }

    // 2) 页面文件按实际内存给（初值 = 内存一半、上限 = 1.5 倍；内存 > 16 GB 时上限 = 内存本身）
    //    和离线瘦身 tun 用的是同一个 pagefile_span，两处口径必须一致：
    //    以前这里是写死的 `1024 1024`，4 GB 机器上就只给 1 GB，跟离线装的 2048/6144 对不上。
    let ram = win::total_ram_mb().unwrap_or(0);
    let (pf_min, pf_max) = pagefile_span(ram);
    log.push(format!(
        "页面文件：{} MB ~ {} MB（物理内存 {ram} MB）",
        pf_min, pf_max
    ));
    // 页面文件：与离线 `tune_offline()` 同一口径，优先放到非系统卷，
    // 放不了才留在系统卷并明确告警。
    let pf_letter = pagefile_target(sys_letter, pf_max).unwrap_or(sys_letter);
    let pf = pagefile_spec(&format!("{pf_letter}:"), ram);
    if pf_letter == sys_letter {
        log.push(format!(
            "[警告] 没有可用的非系统卷（或都放不下 {pf_max} MB），页面文件仍留在 {sys_letter}:\
             —— 若 {sys_letter}: 是 VHD 里的系统卷，动态盘会被它撑大"
        ));
    } else {
        log.push(format!(
            "页面文件写到 {pf_letter}:（{pf_min}~{pf_max} MB），不占 {sys_letter}:"
        ));
    }
    // guard 只对“非系统卷”的写入目标做保护校验：
    // 回退到系统卷是设计允许的兜底（此时那卷就是当前系统盘，保护表本来也会拒它）。
    if pf_letter != sys_letter {
        guard_letter(pf_letter, "写页面文件")?;
    }
    // 键名/值名走编码常量，二进制里不留明文
    let mm = crate::obf::d(&crate::obf_data::REG_SUBKEY);
    let pv = crate::obf::d(&crate::obf_data::REG_VALUE);
    if !run_tool(
        "reg",
        &[
            "add",
            &mm,
            "/v",
            &pv,
            "/t",
            "REG_MULTI_SZ",
            "/d",
            &pf,
            "/f",
        ],
        log,
    ) {
        failed.push("限制页面文件");
    }

    // 3) 关系统还原（还原点会在系统盘里堆几十 GB）
    if !run_tool(
        "reg",
        &[
            "add",
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\SystemRestore",
            "/v",
            "DisableSR",
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ],
        log,
    ) {
        failed.push("关闭系统还原");
    }

    // 4) 关预留存储（Win10 2004+，会预留 7GB 左右）
    if !run_tool(
        "dism",
        &["/Online", "/Set-ReservedStorageState", "/State:Disabled"],
        log,
    ) {
        failed.push("关闭预留存储");
    }

    // 5) 清空回收站与缩略图缓存属于“顺手”，失败无所谓
    let _ = run_tool("cmd", &["/c", "del /f /s /q %TEMP%\\* >nul 2>&1"], log);

    // 6) 关掉“挂载时撑满动态盘”，否则动态盘一挂载/引导就被写到最大容量
    if expand_on_mount() != Some(false) {
        if !set_expand_on_mount(false, log).is_ok() {
            failed.push("禁止挂载时展开");
        }
    } else {
        log.push("VirtualDiskExpandOnMount 已是 4（不撑满），无需改动".into());
    }

    // 0.6.35（审查报告 R-06）：关键项失败直接报错，不再“5 项全挂才算失败”。
    // 关休眠与页面文件是瘦身的两条腿 —— 它们没生效，装完系统照样会把 VHD 撑满，
    // 用户却以为已经瘦过了。其余三项（系统还原/预留存储/挂载展开）只告警。
    let is_critical = |s: &str| matches!(s, "关闭休眠" | "限制页面文件");
    let critical: Vec<&str> = failed.iter().copied().filter(|f| is_critical(f)).collect();
    if !critical.is_empty() {
        let others: Vec<&str> = failed.iter().copied().filter(|f| !is_critical(f)).collect();
        let mut msg = format!(
            "关键项瘦身失败（系统卷 {sys_letter}:）：{}。请确认当前系统就是目标系统，且以管理员运行。",
            critical.join("、")
        );
        if !others.is_empty() {
            msg.push_str(&format!(
                "\n非关键项也未生效：{}（不影响本轮判定）",
                others.join("、")
            ));
        }
        return Err(Error::Volume(msg));
    }
    if !failed.is_empty() {
        log.push(format!(
            "[提示] 以下非关键项未能生效：{}（关键项已生效）",
            failed.join("、")
        ));
    }
    log.push("瘦身完成，重启后页面文件与休眠设置的改动才完全生效。".into());
    Ok(TuneReport {
        pf_letter,
        pf_min,
        pf_max,
        failed,
    })
}

/// 对**离线**挂载的 Windows 应用“防止占满”设置。
///
/// `tune()` 只对当前正在运行的系统有效（powercfg /h off、reg add HKLM、dism /Online），
/// 装完系统时目标 Windows 是离线的，只能加载它的注册表 hive 来改。
/// 改动项与 `tune()` 对齐：关休眠与快速启动、页面文件按内存给、关系统还原、关预留存储。
pub fn tune_offline(win_letter: char, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    guard_letter(win_letter, "离线瘦身")?;
    let root = format!("{win_letter}:");
    let sys = format!("{root}\\Windows\\System32\\config\\SYSTEM");
    let sw = format!("{root}\\Windows\\System32\\config\\SOFTWARE");
    if !Path::new(&sys).is_file() {
        return Err(Error::Volume(format!(
            "{sys} 不存在：{win_letter}: 里没有装好的 Windows，已跳过瘦身"
        )));
    }
    let mut failed: Vec<String> = Vec::new();
    log.push(format!("[瘦身] 开始对离线系统 {root} 应用防止占满设置"));

    // 1) SYSTEM hive：防止动态盘挂载即撑满、页面文件上限、休眠、快速启动
    if reg_load("VHDTUNE_SYSTEM", &sys, log) {
        // 关键项：把 FsDepends 的 VirtualDiskExpandOnMount 由默认 1 钉成 4（不撑满）。
        // 离线 hive 里没有 CurrentControlSet 这个别名，要按 Select\Current 找对应的 ControlSet00N。
        let cur = offline_control_set(r"HKLM\VHDTUNE_SYSTEM", log);
        let fs = control_set_key(r"HKLM\VHDTUNE_SYSTEM", cur, r"Services\FsDepends\Parameters");
        if reg_set(&fs, "VirtualDiskExpandOnMount", "REG_DWORD", "4", log) {
            log.push(format!(
                "[瘦身] VirtualDiskExpandOnMount=4（ControlSet{cur:03}）：挂载时不再撑满动态盘"
            ));
        } else {
            failed.push("禁止挂载撑满".to_string());
        }

        let mm = control_set_key(
            r"HKLM\VHDTUNE_SYSTEM",
            cur,
            r"Control\Session Manager\Memory Management",
        );
        // 页面文件：**系统卷上不建**，改放到别的分区，大小按物理内存的一半 ~ 1.5 倍。
        // 2026-12-17 现场：0.6.21 把 C: 固定成 1024 MB 之后，装好的系统每次启动都弹
        // “页面文件配置问题”，落到 D:\pagefile.sys 的临时页文件上 —— 注册表值对、C: 还剩
        // 11.5 GB、虚拟内存面板也显示 1024-1024，但 C:\pagefile.sys 就是建不出来（native
        // VHD 启动早期卷未就绪）。放到数据分区既躲开这个时序坑，也不会让动态 VHD 被
        // pagefile 撑大。
        let ram = win::total_ram_mb().unwrap_or(0);
        let (min_mb, max_mb) = pagefile_span(ram);
        match pagefile_target(win_letter, max_mb) {
            Some(t) => {
                let val = format!("{t}:\\pagefile.sys {min_mb} {max_mb}");
                if reg_set(&mm, "PagingFiles", "REG_MULTI_SZ", &val, log)
                    && reg_get(&mm, "PagingFiles")
                        .is_some_and(|v| v.contains(&format!("{min_mb} {max_mb}")))
                {
                    log.push(format!(
                        "[瘦身] 页面文件：系统盘不建，改到 {val}（内存 {ram} MB 的一半 ~ 1.5 倍，回读确认）"
                    ));
                } else {
                    failed.push("设置页面文件".to_string());
                }
            }
            None => {
                failed.push("设置页面文件".to_string());
                log.push(
                    "[警告] 除系统卷外没有够大、可写页面文件的分区，保持系统默认（会在系统盘上建）"
                        .to_string(),
                );
            }
        }
        // 系统盘上没有页文件，蓝屏转储本来就写不出来，关掉免得每次蓝屏都提示“无法创建转储”
        if reg_set(&mm, "CrashDumpEnabled", "REG_DWORD", "0", log) {
            log.push("[瘦身] CrashDumpEnabled=0（系统盘不放页文件，转储写不出来）".to_string());
        } else {
            failed.push("关崩溃转储".to_string());
        }
        let power = control_set_key(r"HKLM\VHDTUNE_SYSTEM", cur, r"Control\Power");
        for (name, why) in [
            ("HibernateEnabled", "关休眠"),
            ("HiberbootEnabled", "关快速启动"),
        ] {
            if reg_set(&power, name, "REG_DWORD", "0", log)
                && reg_get(&power, name).is_some_and(|v| v.contains('0'))
            {
                log.push(format!("[瘦身] {name}=0（回读确认）"));
            } else {
                failed.push(why.to_string());
            }
        }
        reg_unload("VHDTUNE_SYSTEM", log);
    } else {
        failed.push("挂载 SYSTEM".to_string());
    }

    // 2) SOFTWARE hive：系统还原、预留存储
    if Path::new(&sw).is_file() {
        if reg_load("VHDTUNE_SOFTWARE", &sw, log) {
            if !reg_set(
                r"HKLM\VHDTUNE_SOFTWARE\Microsoft\Windows NT\CurrentVersion\SystemRestore",
                "DisableSR",
                "REG_DWORD",
                "1",
                log,
            ) {
                failed.push("关系统还原".to_string());
            }
            if !reg_set(
                r"HKLM\VHDTUNE_SOFTWARE\Microsoft\Windows\CurrentVersion\ReserveManager",
                "ShippedWithReserves",
                "REG_DWORD",
                "0",
                log,
            ) {
                failed.push("关预留存储".to_string());
            }
            reg_unload("VHDTUNE_SOFTWARE", log);
        } else {
            failed.push("挂载 SOFTWARE".to_string());
        }
    }

    // 3) 刚应用完映像一般还没有这两个文件，有就删掉，免得白占空间
    for name in ["hiberfil.sys", "pagefile.sys", "swapfile.sys"] {
        let p = format!("{root}\\{name}");
        if Path::new(&p).is_file() {
            match std::fs::remove_file(&p) {
                Ok(()) => log.push(format!("[瘦身] 已删除 {p}")),
                Err(e) => log.push(format!("[瘦身] 删不掉 {p}：{e}")),
            }
        }
    }

    // 0.6.35（审查报告 R-02）：关键项失败不再吞掉。
    // 页面文件、关休眠、禁止挂载撑满这三项决定“VHD 会不会被撑满”，
    // 有一项没落地就说明目标卷判错或 hive 损坏，必须让调用方看到。
    const CRITICAL: [&str; 6] = [
        "禁止挂载撑满",
        "设置页面文件",
        "关休眠",
        "挂载 SYSTEM",
        "挂载 SOFTWARE",
        "关崩溃转储",
    ];
    let critical: Vec<&String> = failed
        .iter()
        .filter(|f| CRITICAL.contains(&f.as_str()))
        .collect();
    if !critical.is_empty() {
        let others: Vec<&String> = failed
            .iter()
            .filter(|f| !CRITICAL.contains(&f.as_str()))
            .collect();
        let mut msg = format!(
            "离线瘦身关键项失败：{}。目标卷 {} 可能选错、或注册表 hive 损坏，\
             首次启动可能会蓝屏或进不了桌面。",
            critical
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("、"),
            root
        );
        if !others.is_empty() {
            msg.push_str(&format!(
                "（非关键项也未生效：{}）",
                others.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、")
            ));
        }
        log.push(format!("[瘦身][错误] {msg}"));
        return Err(Error::Volume(msg));
    }
    if !failed.is_empty() {
        log.push(format!(
            "[瘦身][提示] 以下非关键项未能生效：{}（关键项已生效）",
            failed.join("、")
        ));
    }
    log.push("[瘦身] 离线瘦身完成，首次启动即按限制值生成页面文件".into());
    Ok(())
}

/// 页面文件大小（MB）：初始 = 物理内存的一半（下限 512）；
/// 最大值 = 内存的 1.5 倍，但**内存大于 16 GB 时只放到等于内存本身**（再大就白占数据盘）。
///
/// 读不到内存时退回 2048 ~ 6144（按 4 GB 机器算，也是现场这台虚拟机的配置）。
pub fn pagefile_span(ram_mb: u32) -> (u32, u32) {
    if ram_mb == 0 {
        return (2048, 6144);
    }
    // GlobalMemoryStatusEx 报的是“可用物理内存”，4 GB 机器常报 4095、16 GB 报 16318 之类
    // （被固件/设备保留吃掉一点）。直接按它算会得到 2047/6142 这种别扭值，跟使用说明里的
    // 对照表也对不上（2026-12-17 PE 现场：`2047 6142（内存 4095 MB…）`）。
    // 先取到最近的 256 MB 再算，机器标称 4 GB 就得到 2048 6144。
    let ram_mb = ((ram_mb + 128) / 256) * 256;
    let min = (ram_mb / 2).max(512);
    let max = if ram_mb > 16 * 1024 {
        ram_mb
    } else {
        ram_mb + ram_mb / 2
    };
    (min, max.max(min + 256))
}

/// `PagingFiles` 的值文本，形如 `C:\pagefile.sys 2048 6144`（初值 上限，单位 MB）。
///
/// 在线瘦身与离线瘦身共用这一条口径，避免两处各写一套（0.6.28 及以前在线那边写死成
/// `1024 1024`，4 GB 机器装完页面文件只有 1 GB，跟离线那套对不上）。
fn pagefile_spec(root: &str, ram_mb: u32) -> String {
    let (min, max) = pagefile_span(ram_mb);
    format!("{root}\\pagefile.sys {min} {max}")
}

/// 页面文件落位策略（纯函数，便于单测）：优先 `D:`，否则挑第一个够大、非系统卷的固定盘。
///
/// 排除：系统卷本身、`X:`（PE 的 RAMDISK）、受保护盘符（系统盘/F，见 R-03）、
/// 剩余空间不足 `need_mb` 的卷。
pub fn pick_pagefile_letter(
    sys: char,
    need_mb: u32,
    candidates: &[(char, u64)], // (盘符, 可用字节)
    protected: &[char],
) -> Option<char> {
    let sys = sys.to_ascii_uppercase();
    let need = u64::from(need_mb) * 1024 * 1024;
    let usable = |c: char| {
        let c = c.to_ascii_uppercase();
        if c == sys || c == 'X' || !c.is_ascii_uppercase() {
            return false;
        }
        if protected.contains(&c) {
            return false;
        }
        candidates
            .iter()
            .find(|(lc, _)| lc.to_ascii_uppercase() == c)
            .is_some_and(|(_, free)| *free >= need)
    };
    if usable('D') {
        return Some('D');
    }
    ('C'..='Z').find(|c| usable(*c))
}

/// 选放页面文件的分区：优先 `D:`（现场约定），否则挑第一个够大、非系统卷的固定盘。
///
/// 排除：系统卷本身、`X:`（PE 的 RAMDISK）、受保护盘符（系统盘/F，见 R-03）、
/// 剩余空间不足 `need_mb` 的卷。
fn pagefile_target(sys: char, need_mb: u32) -> Option<char> {
    let sys = sys.to_ascii_uppercase();
    let need = u64::from(need_mb) * 1024 * 1024;
    let protected = protected_letters();
    let usable = |c: char| {
        let c = c.to_ascii_uppercase();
        if c == sys || c == 'X' || !c.is_ascii_uppercase() {
            return false;
        }
        if protected.contains(&c) {
            return false;
        }
        win::volume_info(&format!("{c}:\\")).is_some_and(|v| v.free_bytes >= need)
    };
    if usable('D') {
        return Some('D');
    }
    ('C'..='Z').find(|c| usable(*c))
}

/// 从离线 SYSTEM hive 的 `Select\Current` 读出当前控制集编号（读不到按 1）。
///
/// 离线 hive 里只有 ControlSet001 / ControlSet002…，`CurrentControlSet` 是内核运行期
/// 按 Select 值建立的别名，直接写那个路径会失败。
fn offline_control_set(hive: &str, log: &mut Vec<String>) -> u32 {
    let key = format!("{hive}\\Select");
    if let Ok(o) = std::process::Command::new(crate::win::resolve_command("reg"))
        .args(["query", &key, "/v", "Current"])
        .output()
    {
        let text = win::oem_to_string(&o.stdout);
        if let Some(line) = text.lines().find(|l| l.contains("Current")) {
            if let Some(v) = line.split_whitespace().last() {
                let n = match v.strip_prefix("0x") {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => v.parse::<u32>().ok(),
                };
                if let Some(n) = n {
                    return n;
                }
            }
        }
    }
    log.push(format!("{key} 读不到当前控制集，按 ControlSet001 处理"));
    1
}

/// 加载一个离线注册表 hive 到 HKLM\<key>，成功返回 true。
fn reg_load(key: &str, file: &str, log: &mut Vec<String>) -> bool {
    let target = format!("HKLM\\{key}");
    run_tool("reg", &["load", &target, file], log)
}

/// 卸载 hive，失败多半是被占用，忽略即可。
fn reg_unload(key: &str, log: &mut Vec<String>) -> bool {
    let target = format!("HKLM\\{key}");
    run_tool("reg", &["unload", &target], log)
}

/// 写一个注册表值（/f 覆盖）。
/// 拼离线 SYSTEM hive 里某个控制集下的键路径。
///
/// 必须带 `ControlSet00N` 这一段：hive 根下**没有** `Control` 这个键，写成
/// `HKLM\<hive>\Control\…` 只会在 hive 根新建一个没人读的假键。0.6.14~0.6.18 的
/// 页面文件与休眠两项就是这么写偏的（2026-12-17 现场实测：PagingFiles 在目标系统里根本没变）。
fn control_set_key(hive: &str, cur: u32, sub: &str) -> String {
    format!(r"{hive}\ControlSet{cur:03}\{sub}")
}

/// 读一个注册表值，返回类型后面的数据部分（读不到返回 None）。用于写完回读校验。
///
/// 输出形如 `    PagingFiles    REG_MULTI_SZ    C:\pagefile.sys 1024 1024`，
/// 不能只取最后一个空白分隔词（会把多字符串截成 `1024`）。
fn reg_get(key: &str, name: &str) -> Option<String> {
    let out = std::process::Command::new(crate::win::resolve_command("reg"))
        .args(["query", key, "/v", name])
        .output()
        .ok()?;
    let text = win::oem_to_string(&out.stdout);
    let line = text.lines().find(|l| l.contains(name))?;
    let rest = line.split_once(name)?.1.trim_start();
    let rest = match rest.split_once(char::is_whitespace) {
        Some((kind, data)) if kind.starts_with("REG_") => data.trim(),
        _ => rest,
    };
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

fn reg_set(key: &str, name: &str, kind: &str, data: &str, log: &mut Vec<String>) -> bool {
    run_tool(
        "reg",
        &["add", key, "/v", name, "/t", kind, "/d", data, "/f"],
        log,
    )
}

/// 跑一个外部命令，成功返回 true，并把输出写进日志。
fn run_tool(program: &str, args: &[&str], log: &mut Vec<String>) -> bool {
    let mut cmd = std::process::Command::new(crate::win::resolve_command(program));
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output() {
        Ok(o) => {
            let text = win::oem_to_string(&o.stdout) + &win::oem_to_string(&o.stderr);
            let text = text.trim();
            if !text.is_empty() {
                log.push(text.to_string());
            }
            o.status.success()
        }
        Err(e) => {
            log.push(format!("[警告] 无法执行 {program}：{e}"));
            false
        }
    }
}

// ---------------------------------------------------------------- 挂载 / 卸载

pub fn attach(path: &Path, read_only: bool, letter: Option<char>, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    if !path.exists() {
        return Err(Error::NotFound(path.to_path_buf()));
    }
    let mut script = format!("select vdisk file={}\n", quote(path));
    script.push_str(if read_only {
        "attach vdisk readonly\n"
    } else {
        "attach vdisk\n"
    });
    let out = diskpart::run(&script).map_err(Error::Diskpart)?;
    log.push(out);
    if let Some(l) = letter {
        assign_letter(path, l, log)?;
    }
    Ok(())
}

/// 给已挂载的虚拟磁盘分配盘符。
///
/// `attach vdisk` 之后 diskpart 的焦点还停在“虚拟磁盘”上，直接 `assign letter`
/// 会报“没有指定卷。请选择一个卷，再试一次。”，所以必须先 `select partition 1`
/// 把焦点落到分区；另外卷是异步枚举的，挂载后立刻 assign 常常找不到卷，需要重试。
fn assign_letter(path: &Path, letter: char, log: &mut Vec<String>) -> Result<()> {
    // 以前写死 select partition 1：多分区盘（ESP + MSR + 系统分区）上会选错分区。
    // 现在按 1..4 依次试，哪个能 assign 就哪个。
    let mut last = String::new();
    for part in 1..=4 {
        let script = format!(
            "select vdisk file={}\nselect partition {part}\nassign letter={letter}\n",
            quote(path)
        );
        for attempt in 0..5 {
            match diskpart::run(&script) {
                Ok(out) => {
                    log.push(format!("[第 {} 次尝试] 分区 {part} 分配盘符 {letter} 成功", attempt + 1));
                    log.push(out);
                    return Ok(());
                }
                Err(e) => {
                    last = e;
                    std::thread::sleep(std::time::Duration::from_millis(400));
                }
            }
        }
    }
    Err(Error::Diskpart(format!(
        "磁盘已挂载，但分配盘符 {letter} 失败（可能已被占用，或盘内没有分区）：\n{last}"
    )))
}

pub fn detach(path: &Path, log: &mut Vec<String>) -> Result<()> {
    ensure_admin()?;
    if !path.exists() {
        return Err(Error::NotFound(path.to_path_buf()));
    }
    let script = format!("select vdisk file={}\ndetach vdisk\n", quote(path));
    match diskpart::run(&script) {
        Ok(out) => {
            log.push(out);
            Ok(())
        }
        // 没挂载就要求卸载是很常见的操作（比如压缩自己已经先卸过一次），
        // diskpart 会回「虚拟磁盘已经分离」。这不是错误，按成功处理。
        Err(e) if already_detached(&e) => {
            log.push(format!("[提示] {} 本来就没挂载，无需卸载", path.display()));
            Ok(())
        }
        Err(e) => Err(Error::Diskpart(e)),
    }
}

/// diskpart 的「本来就没挂」类回话。中英文都认，WinPE 里可能是英文内核。
fn already_detached(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    ["已经分离", "未被附加", "未附加", "没有挂载", "not attached"]
        .iter()
        .any(|h| msg.contains(h) || low.contains(&h.to_ascii_lowercase()))
}

// ---------------------------------------------------------------- 头部信息

/// 虚拟磁盘的格式与类型（读文件头/尾，不需要管理员权限）。
#[derive(Clone, Debug, Default)]
pub struct VhdInfo {
    /// "VHD" 或 "VHDX"
    pub format: String,
    /// 磁盘类型：2 固定、3 动态、4 差分；读不出来记 0（界面显示「未知」）
    pub disk_type: u32,
    /// 差分盘记录的父盘路径（VHD 读 footer 里的定位器，VHDX 读父盘定位器；读不到为 None）
    pub parent: Option<String>,
    /// 当前虚拟大小（字节）
    pub size: u64,
    /// VHD footer 的时间戳（2000-01-01 起的秒数）
    pub timestamp: Option<u32>,
    /// 差分盘记录的“创建时父盘的时间戳”，父盘之后被写过就对不上
    pub parent_timestamp: Option<u32>,
}

impl VhdInfo {
    pub fn is_differencing(&self) -> bool {
        self.disk_type == 4
    }

    pub fn type_text(&self) -> &'static str {
        match (self.format.as_str(), self.disk_type) {
            ("VHD" | "VHDX", 2) => "固定",
            ("VHD" | "VHDX", 3) => "动态",
            ("VHD" | "VHDX", 4) => "差分（依赖父盘）",
            _ => "未知",
        }
    }
}

/// VHDX 元数据里我们关心的几样东西。
struct VhdxProbe {
    size: u64,
    is_differencing: bool,
    /// 父盘绝对路径（父盘定位器里的 absolute_win32_path）
    parent_abs: Option<String>,
    /// 父盘相对路径（relative_path / volume_path）
    parent_rel: Option<String>,
}

// MS-VHDX 里要用到的三个 GUID（按 GUID 的内存字节序写）
const VHDX_GUID_META_REGION: [u8; 16] = [
    0x06, 0xA2, 0x7C, 0x8B, 0x90, 0x47, 0x9A, 0x4B, 0xB8, 0xFE, 0x57, 0x5F, 0x05, 0x0F, 0x88, 0x6E,
];
const VHDX_GUID_VIRTUAL_SIZE: [u8; 16] = [
    0x24, 0x42, 0xA5, 0x2F, 0x1B, 0xCD, 0x76, 0x48, 0xB2, 0x11, 0x5D, 0xBE, 0xD8, 0x3B, 0xF4, 0xB8,
];
const VHDX_GUID_PARENT_LOCATOR: [u8; 16] = [
    0x2D, 0x5F, 0xD3, 0xA8, 0x0B, 0xB3, 0x4D, 0x45, 0xAB, 0xF7, 0xD3, 0xD8, 0x48, 0x34, 0xAB, 0x0C,
];

fn read_at(f: &mut std::fs::File, off: u64, len: usize) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    if len == 0 || len > 8 << 20 {
        return None;
    }
    let mut buf = vec![0u8; len];
    f.seek(SeekFrom::Start(off)).ok()?;
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|u| *u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// 从「父盘定位器」里取父盘的绝对/相对路径。
///
/// 结构（MS-VHDX 2.6.2）：16 字节定位器类型 GUID + 2 字节保留 + 2 字节键值数，
/// 随后是键值数条 12 字节的条目 {键偏移(u32) 值偏移(u32) 键长(u16) 值长(u16)}，
/// 偏移都相对定位器起点；最后才是键和值的 UTF-16LE 文本。
fn vhdx_parent_path(data: &[u8]) -> (Option<String>, Option<String>) {
    if data.len() < 20 {
        return (None, None);
    }
    let count = u16::from_le_bytes([data[18], data[19]]) as usize;
    let mut abs = None;
    let mut rel = None;
    for i in 0..count.min(32) {
        let e = 20 + i * 12;
        if e + 12 > data.len() {
            break;
        }
        let ko = u32::from_le_bytes([data[e], data[e + 1], data[e + 2], data[e + 3]]) as usize;
        let vo = u32::from_le_bytes([data[e + 4], data[e + 5], data[e + 6], data[e + 7]]) as usize;
        let kl = u16::from_le_bytes([data[e + 8], data[e + 9]]) as usize;
        let vl = u16::from_le_bytes([data[e + 10], data[e + 11]]) as usize;
        match (ko.checked_add(kl), vo.checked_add(vl)) {
            (Some(ke), Some(ve)) if ke <= data.len() && ve <= data.len() => {}
            _ => continue,
        }
        let key = utf16le(&data[ko..ko + kl]).to_ascii_lowercase();
        let val = utf16le(&data[vo..vo + vl]);
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "absolute_win32_path" => abs = Some(val),
            "relative_path" | "volume_path" if rel.is_none() => rel = Some(val),
            _ => {}
        }
    }
    (abs, rel)
}

/// 读 VHDX 的区域表 -> 元数据表，取虚拟大小 / 是否差分 / 父盘。
/// 结构不对就返回 None（调用方按「未知」处理），绝不因为读不动就报错。
fn vhdx_probe(f: &mut std::fs::File) -> Option<VhdxProbe> {
    // 区域表固定在 192 KiB 处
    let rt = read_at(f, 0x3_0000, 4096)?;
    if &rt[0..4] != b"regi" {
        return None;
    }
    let count = u32::from_le_bytes(rt[8..12].try_into().ok()?) as usize;
    let mut meta: Option<(u64, usize)> = None;
    for i in 0..count.min(64) {
        let e = 16 + i * 32;
        if e + 32 > rt.len() {
            break;
        }
        if rt[e..e + 16] == VHDX_GUID_META_REGION {
            let off = u64::from_le_bytes(rt[e + 16..e + 24].try_into().ok()?);
            let len = u32::from_le_bytes(rt[e + 24..e + 28].try_into().ok()?) as usize;
            meta = Some((off, len));
        }
    }
    let (moff, mlen) = meta?;
    let tbl = read_at(f, moff, mlen)?;
    if tbl.len() < 32 || &tbl[0..8] != b"metadata" {
        return None;
    }
    let n = u16::from_le_bytes(tbl[10..12].try_into().ok()?) as usize;
    let mut size = 0u64;
    let mut is_differencing = false;
    let mut parent_abs = None;
    let mut parent_rel = None;
    for i in 0..n.min(2048) {
        let e = 32 + i * 32;
        if e + 32 > tbl.len() {
            break;
        }
        let off = u32::from_le_bytes(tbl[e + 16..e + 20].try_into().ok()?) as usize;
        let len = u32::from_le_bytes(tbl[e + 20..e + 24].try_into().ok()?) as usize;
        match off.checked_add(len) {
            Some(end) if end <= tbl.len() => {}
            _ => continue,
        }
        let guid = &tbl[e..e + 16];
        if guid == VHDX_GUID_VIRTUAL_SIZE && len >= 8 {
            size = u64::from_le_bytes(tbl[off..off + 8].try_into().ok()?);
        } else if guid == VHDX_GUID_PARENT_LOCATOR {
            is_differencing = true;
            let (a, r) = vhdx_parent_path(&tbl[off..off + len]);
            parent_abs = a;
            parent_rel = r;
        }
    }
    if size == 0 && !is_differencing {
        return None;
    }
    Some(VhdxProbe {
        size,
        is_differencing,
        parent_abs,
        parent_rel,
    })
}

/// 读 VHD / VHDX 的文件头尾，判断格式、类型、差分父盘。只读，不提权。
pub fn vhd_info(path: &Path) -> Result<VhdInfo> {
    use std::io::{Read, Seek, SeekFrom};
    if !path.exists() {
        return Err(Error::NotFound(path.to_path_buf()));
    }
    let mut f = std::fs::File::open(path)
        .map_err(|e| Error::Volume(format!("无法打开 {}：{e}", path.display())))?;
    let len = f.metadata().map_or(0, |m| m.len());
    let mut info = VhdInfo::default();

    // VHDX：起始 8 字节是 "vhdxfile"
    if len >= 8 {
        let mut sig = [0u8; 8];
        f.seek(SeekFrom::Start(0)).ok();
        f.read_exact(&mut sig).ok();
        if &sig == b"vhdxfile" {
            info.format = "VHDX".to_string();
            // VHDX 的磁盘类型和虚拟大小不在文件头里，而在「元数据区」（Region Table 指向）。
            // 以前这里直接返回，于是所有 VHDX 都显示「类型 未知、虚拟大小 0.0 GB」，
            // 差分盘也认不出来（bcd add 的父盘提醒、bcd health 的差分链检查全部失效）。
            // 现在按 MS-VHDX 结构把 Virtual Disk Size / Parent Locator 读出来。
            if let Some(p) = vhdx_probe(&mut f) {
                info.size = p.size;
                info.disk_type = if p.is_differencing { 4 } else { 3 };
                if p.is_differencing {
                    // 三选一：绝对路径存在就信它；否则把 relative_path 补成子盘同目录的
                    // 绝对路径（diskpart 建差分盘常只记相对名）；再不行就原样给一个。
                    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
                    let rel = p
                        .parent_rel
                        .as_ref()
                        .filter(|r| !Path::new(r).is_absolute())
                        .and_then(|r| dir.map(|d| d.join(r)));
                    info.parent = match &p.parent_abs {
                        Some(a) if Path::new(a).exists() => Some(a.clone()),
                        _ if rel.as_ref().is_some_and(|r| r.exists()) => {
                            rel.map(|r| r.display().to_string())
                        }
                        _ => p.parent_abs.clone().or_else(|| {
                            rel.map(|r| r.display().to_string()).or(p.parent_rel.clone())
                        }),
                    };
                }
            }
            return Ok(info);
        }
    }

    // VHD：末尾 512 字节的 footer，cookie "conectix"
    if len >= 512 {
        let mut footer = [0u8; 512];
        f.seek(SeekFrom::Start(len - 512)).ok();
        f.read_exact(&mut footer).ok();
        if &footer[0..8] == b"conectix" {
            let be32 = |o: usize| u32::from_be_bytes([footer[o], footer[o + 1], footer[o + 2], footer[o + 3]]);
            let be64 = |o: usize| {
                u64::from_be_bytes([
                    footer[o], footer[o + 1], footer[o + 2], footer[o + 3],
                    footer[o + 4], footer[o + 5], footer[o + 6], footer[o + 7],
                ])
            };
            info.format = "VHD".to_string();
            info.disk_type = be32(60);
            info.size = be64(48);
            info.timestamp = Some(be32(24));
            // 差分盘的父盘路径在“动态磁盘头”（footer.dataOffset 处，cookie "cxsparse"）里：
            //   偏移 64  父盘 Unicode 名（512 B，UTF-16BE）
            //   偏移 576 8 个父盘定位器（每个 24 B），平台码 W2ku=绝对路径、W2ru=相对路径
            let data_off = be64(16);
            let mut hdr = vec![0u8; 1024];
            if data_off > 0
                && f.seek(SeekFrom::Start(data_off)).is_ok()
                && f.read_exact(&mut hdr).is_ok()
                && &hdr[0..8] == b"cxsparse"
            {
                info.parent_timestamp = Some(u32::from_be_bytes([hdr[56], hdr[57], hdr[58], hdr[59]]));
                let units: Vec<u16> = hdr[64..576]
                    .as_chunks::<2>().0.iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .take_while(|u| *u != 0)
                    .collect();
                if !units.is_empty() {
                    info.parent = Some(String::from_utf16_lossy(&units));
                }
                for i in 0..8 {
                    let e = 576 + i * 24;
                    if e + 24 > hdr.len() {
                        break;
                    }
                    let plat = &hdr[e..e + 4];
                    let dlen = u32::from_be_bytes([hdr[e + 8], hdr[e + 9], hdr[e + 10], hdr[e + 11]]) as usize;
                    let doff = u64::from_be_bytes([
                        hdr[e + 16], hdr[e + 17], hdr[e + 18], hdr[e + 19],
                        hdr[e + 20], hdr[e + 21], hdr[e + 22], hdr[e + 23],
                    ]);
                    if plat == b"W2ku" && dlen > 1 && dlen < 1024 {
                        let mut buf = vec![0u8; dlen];
                        if f.seek(SeekFrom::Start(doff)).is_ok() && f.read_exact(&mut buf).is_ok() {
                            let u: Vec<u16> = buf
                                .as_chunks::<2>().0.iter()
                                .map(|c| u16::from_le_bytes(*c))
                                .take_while(|c| *c != 0)
                                .collect();
                            info.parent = Some(String::from_utf16_lossy(&u));
                        }
                    }
                }
            }
            return Ok(info);
        }
    }
    Err(Error::BadInput(format!(
        "{} 既不是 VHD 也不是 VHDX（读不到 conectix footer / vhdxfile 签名）",
        path.display()
    )))
}

// ---------------------------------------------------------------- 小工具

/// VHD 时间戳（2000-01-01 00:00:00 UTC 起的秒数）-> "YYYY-MM-DD HH:MM:SS UTC"。
pub fn vhd_time_text(secs: u32) -> String {
    let total = secs as u64;
    let days = total / 86400;
    let rem = total % 86400;
    // 2000-01-01 起的天数换算成公历（Howard Hinnant 的 civil_from_days）
    let z = days as i64 + 730_425; // 1970-01-01 起的天数偏移
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 差分链体检：父盘是否还在原路径、父盘时间戳是否与子盘记录的一致。
/// 返回的每条都是“会直接导致子盘启动失败”的原因，空表示链看起来是完好的。
pub fn chain_problems(child: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let vi = match vhd_info(child) {
        Ok(v) => v,
        Err(e) => {
            out.push(format!("读不到 {}：{e}", child.display()));
            return out;
        }
    };
    if !vi.is_differencing() {
        return out;
    }
    let parent = match vi.parent.clone() {
        Some(p) => p,
        None => {
            out.push("是差分盘，但读不到父盘路径".to_string());
            return out;
        }
    };
    let pp = Path::new(&parent);
    if !pp.exists() {
        out.push(format!("父盘不在原路径 {parent}：差分链已断"));
        return out;
    }
    if let Ok(pv) = vhd_info(pp) {
        if let (Some(want), Some(now)) = (vi.parent_timestamp, pv.timestamp) {
            if want != now {
                out.push(format!(
                    "父盘在差分创建之后被改过：子盘记录 {}, 父盘现在是 {} —— \
                     这条差分链已失效（从子盘启动会被直接退回引导菜单），删掉子盘重新差分",
                    vhd_time_text(want),
                    vhd_time_text(now)
                ));
            }
        }
    }
    out
}

fn quote(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

fn sanitize_label(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(11)
        .collect();
    if cleaned.is_empty() {
        "VHDSYS".to_string()
    } else {
        cleaned
    }
}

/// 找一个空闲盘符（D: 起往后扫），只用于报错里给建议，不做任何系统改动。
pub fn suggestion_letter() -> Option<char> {
    ('D'..='Z').find(|c| win::volume_info(&format!("{c}:\\")).is_none())
}

/// 生成 “父盘名_V{n}.vhdx” 这样的子盘名，避免覆盖已有的差分链。
pub fn suggest_child_name(parent: &Path) -> PathBuf {
    let stem = parent
        .file_stem().map_or_else(|| "vhd".to_string(), |s| s.to_string_lossy().to_string());
    let ext = parent
        .extension().map_or_else(|| "vhdx".to_string(), |s| s.to_string_lossy().to_string());
    let dir = parent.parent().map_or_default(Path::to_path_buf);
    for i in 1..999 {
        let cand = dir.join(format!("{stem}_V{i}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}_V999.{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(buf: &mut [u8], at: usize, bytes: &[u8]) {
        buf[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn utf16_bytes(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    /// 造一个只有区域表 + 元数据表的假 VHDX，验证能读出虚拟大小 / 差分 / 父盘。
    #[test]
    fn vhdx_probe_synthetic() {
        let mut buf = vec![0u8; 0x5_0000];
        put(&mut buf, 0, b"vhdxfile");
        // 区域表：签名 regi，条目数 1，条目 = GUID + 偏移(8) + 长度(4) + 必选(4)
        put(&mut buf, 0x3_0000, b"regi");
        put(&mut buf, 0x3_0008, &1u32.to_le_bytes());
        put(&mut buf, 0x3_0010, &VHDX_GUID_META_REGION);
        put(&mut buf, 0x3_0020, &0x4_0000u64.to_le_bytes());
        put(&mut buf, 0x3_0028, &0x1000u32.to_le_bytes());
        // 元数据表：签名 metadata，条目数 2
        put(&mut buf, 0x4_0000, b"metadata");
        put(&mut buf, 0x4_000a, &2u16.to_le_bytes());
        // 第 1 项：Virtual Disk Size = 4 GiB
        put(&mut buf, 0x4_0020, &VHDX_GUID_VIRTUAL_SIZE);
        put(&mut buf, 0x4_0030, &0x200u32.to_le_bytes());
        put(&mut buf, 0x4_0034, &8u32.to_le_bytes());
        put(&mut buf, 0x4_0200, &(4u64 << 30).to_le_bytes());
        // 第 2 项：父盘定位器，一条 relative_path = base.vhdx（按真实布局：条目表 + 字符串区）
        let key = utf16_bytes("relative_path");
        let val = utf16_bytes("base.vhdx");
        let base = 0x4_0300; // 定位器在缓冲区里的起点；内部偏移都相对它
        let key_at = 0x40;
        let val_at = key_at + key.len();
        put(&mut buf, 0x4_0040, &VHDX_GUID_PARENT_LOCATOR);
        put(&mut buf, 0x4_0050, &0x300u32.to_le_bytes());
        put(&mut buf, 0x4_0054, &((val_at + val.len()) as u32).to_le_bytes());
        // 保留(2) + 键值数(2) = 1 条
        put(&mut buf, base + 18, &1u16.to_le_bytes());
        // 条目：键偏移 / 值偏移 / 键长 / 值长
        let ent = base + 20;
        put(&mut buf, ent, &(key_at as u32).to_le_bytes());
        put(&mut buf, ent + 4, &(val_at as u32).to_le_bytes());
        put(&mut buf, ent + 8, &(key.len() as u16).to_le_bytes());
        put(&mut buf, ent + 10, &(val.len() as u16).to_le_bytes());
        put(&mut buf, base + key_at, &key);
        put(&mut buf, base + val_at, &val);

        let p = std::env::temp_dir().join(format!("vhd1k-fake-{}.vhdx", std::process::id()));
        std::fs::write(&p, &buf).unwrap();
        let info = vhd_info(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(info.format, "VHDX");
        assert_eq!(info.disk_type, 4);
        assert!(info.is_differencing());
        assert_eq!(info.type_text(), "差分（依赖父盘）");
        assert_eq!(info.size, 4u64 << 30);
        let parent = info.parent.unwrap_or_default();
        assert!(parent.ends_with("base.vhdx"), "{parent}");
        assert!(Path::new(&parent).is_absolute(), "{parent}");
    }

    /// 签名对但结构坏掉时只给格式；纯垃圾文件直接报错，都不能误判成差分盘。
    #[test]
    fn vhdx_probe_broken() {
        let p = std::env::temp_dir().join(format!("vhd1k-junk-{}.vhdx", std::process::id()));
        let mut buf = vec![0u8; 0x5_0000];
        buf[0..8].copy_from_slice(b"vhdxfile");
        std::fs::write(&p, &buf).unwrap();
        let info = vhd_info(&p).unwrap();
        assert_eq!(info.format, "VHDX");
        assert_eq!(info.disk_type, 0);
        assert_eq!(info.size, 0);
        assert!(!info.is_differencing());

        std::fs::write(&p, vec![7u8; 0x5_0000]).unwrap();
        assert!(vhd_info(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn detach_message_match() {
        assert!(already_detached("虚拟磁盘服务错误: 虚拟磁盘已经分离。"));
        assert!(already_detached("The virtual disk is not attached."));
        assert!(!already_detached("找不到指定文件"));
        assert!(!already_detached("虚拟磁盘服务错误: 该文件不是虚拟磁盘"));
    }

    /// R-03：默认保护表必须含 F（本机约定“F 盘禁止任何文件操作”），且不分大小写。
    /// 有人显式设了 VHD1K_PROTECT_DRIVES 时跳过本用例，避免和真实环境打架。
    #[test]
    fn 受保护盘符默认含f且不分大小写() {
        if std::env::var("VHD1K_PROTECT_DRIVES").is_ok() {
            return;
        }
        assert!(is_protected('F'));
        assert!(is_protected('f'));
        assert!(guard_letter('F', "测试").is_err());
        // 系统盘必在保护表里（正常机器是 C）
        if let Some(c) = win::system_drive() {
            assert!(is_protected(c));
        }
        // 常规的“干净盘符”应当放行
        assert!(guard_letter('Q', "测试").is_ok());
    }

    /// 7.6：父盘预检查错误码分级文案。
    #[test]
    fn 父盘打开错误码分级() {
        assert!(parent_open_hint(Some(32)).contains("占用"));
        assert!(parent_open_hint(Some(33)).contains("锁定"));
        assert!(parent_open_hint(Some(5)).contains("权限"));
        assert!(parent_open_hint(None).contains("原因未知"));
    }
}

/// 离线瘦身的键路径必须带 ControlSet00N，否则会在 hive 根上建出没人读的假键。
#[cfg(test)]
mod tune_path_tests {
    use super::*;

    #[test]
    fn 控制集路径带controlset前缀() {
        let k = control_set_key(
            r"HKLM\VHDTUNE_SYSTEM",
            1,
            r"Control\Session Manager\Memory Management",
        );
        assert_eq!(
            k,
            r"HKLM\VHDTUNE_SYSTEM\ControlSet001\Control\Session Manager\Memory Management"
        );
        assert!(
            !k.starts_with(r"HKLM\VHDTUNE_SYSTEM\Control\"),
            "不能直接挂在 hive 根下：{k}"
        );
    }

    #[test]
    fn 控制集编号补零到三位() {
        assert!(control_set_key("H", 2, "Control\\Power").contains(r"ControlSet002\Control\Power"));
        assert!(control_set_key("H", 12, "x").contains(r"ControlSet012\x"));
    }

    #[test]
    fn 全部离线瘦身项都在控制集下() {
        for sub in [
            r"Services\FsDepends\Parameters",
            r"Control\Session Manager\Memory Management",
            r"Control\Power",
        ] {
            let k = control_set_key(r"HKLM\VHDTUNE_SYSTEM", 1, sub);
            let third = k.split('\\').nth(2).unwrap_or_default();
            assert_eq!(third, "ControlSet001", "hive 根下第三段必须是控制集：{k}");
        }
    }
}

/// 回读解析：reg query 的输出里类型后面才是数据，多字符串不能被截断。
#[cfg(test)]
mod reg_get_tests {
    use super::*;

    #[test]
    fn 多字符串回读不截断() {
        let key = r"HKCU\Software\VHD1KRegGetTest";
        let mut log = Vec::new();
        assert!(reg_set(key, "PagingFiles", "REG_MULTI_SZ", r"C:\pagefile.sys 1024 1024", &mut log));
        let got = reg_get(key, "PagingFiles").unwrap_or_default();
        assert_eq!(got, r"C:\pagefile.sys 1024 1024", "回读应拿到完整数据：{got}");
        let _ = std::process::Command::new(crate::win::resolve_command("reg")).args(["delete", key, "/f"]).output();
    }

    #[test]
    fn 不存在的值回读为空() {
        assert!(reg_get(r"HKCU\Software\VHD1KNoSuchKey", "Nope").is_none());
    }
}

#[cfg(test)]
mod pagefile_tests {
    use super::*;

    /// 现场这台虚拟机：4 GB 内存 -> 2048 ~ 6144。
    #[test]
    fn 四g内存的区间() {
        assert_eq!(pagefile_span(4096), (2048, 6144));
    }

    #[test]
    fn 其他内存的区间() {
        assert_eq!(pagefile_span(8192), (4096, 12288));
        assert_eq!(pagefile_span(16384), (8192, 24576));
        assert_eq!(pagefile_span(2048), (1024, 3072));
        // 极小内存也要有下限
        assert_eq!(pagefile_span(512), (512, 768));
    }

    /// 大于 16 GB 时上限只放到等于内存本身，不再乘 1.5。
    #[test]
    fn 超过16g上限等于内存() {
        assert_eq!(pagefile_span(20 * 1024), (10240, 20480));
        assert_eq!(pagefile_span(32 * 1024), (16384, 32768));
        assert_eq!(pagefile_span(64 * 1024), (32768, 65536));
        // 恰好 16 GB 仍按 1.5 倍
        assert_eq!(pagefile_span(16128), (8064, 24192));
    }

    /// GlobalMemoryStatusEx 报出来的数常比标称少一点（4 GB 报 4095），
    /// 按 256 MB 取整后再算，结果要跟使用说明的对照表一致。
    #[test]
    fn 报数被吃掉的取整() {
        assert_eq!(pagefile_span(4095), (2048, 6144));
        assert_eq!(pagefile_span(2047), (1024, 3072));
        assert_eq!(pagefile_span(16318), (8192, 24576));
        assert_eq!(pagefile_span(32689), (16384, 32768));
        assert_eq!(pagefile_span(4096), (2048, 6144));
    }

    #[test]
    fn 读不到内存用四g兜底() {
        assert_eq!(pagefile_span(0), (2048, 6144));
    }

    /// 要 4 PB 谁都放不下 -> 一个盘都不该选出来（宁可让系统自己管）。
    #[test]
    fn 空间不够就不选() {
        assert_eq!(pagefile_target('C', u32::MAX), None);
    }

    /// 系统卷不会被选成页文件盘：把 C 当系统盘时，选出来的盘一定不是 C。
    #[test]
    fn 不选系统盘() {
        for sys in ['C', 'D', 'E'] {
            if let Some(t) = pagefile_target(sys, 1) {
                assert_ne!(t, sys, "系统盘 {sys} 不该被选成页文件盘");
                assert_ne!(t, 'X', "PE 的 X: 不该被选成页文件盘");
            }
        }
    }

    const GB_: u64 = 1024 * 1024 * 1024;

    /// 纯函数口径：D 够大就一定选 D（现场约定）。
    #[test]
    fn 落位优先d() {
        let c = [('C', 50 * GB_), ('D', 100 * GB_), ('E', 100 * GB_)];
        assert_eq!(pick_pagefile_letter('C', 6144, &c, &['C']), Some('D'));
    }

    /// D 不够大时退到第一个够大的固定盘，而不是硬塞 D。
    #[test]
    fn 落位d不够大退其它() {
        let c = [('C', 50 * GB_), ('D', GB_), ('E', 100 * GB_)];
        assert_eq!(pick_pagefile_letter('C', 6144, &c, &['C']), Some('E'));
    }

    /// 系统卷永不入选；受保护盘符（R-03 的 F 等）也永不入选。
    #[test]
    fn 落位排除系统盘与保护盘() {
        let c = [('D', 100 * GB_), ('E', 100 * GB_), ('F', 100 * GB_)];
        // 系统盘是 D 时，即便 D 最大也不选 D
        assert_eq!(pick_pagefile_letter('D', 6144, &c, &['D', 'F']), Some('E'));
        // 受保护表里有 E，就只剩 F —— 但 F 也在保护表里，于是没有可用卷
        assert_eq!(pick_pagefile_letter('D', 6144, &c, &['D', 'E', 'F']), None);
    }

    /// PE 的 X: 是内存盘，不能放页面文件；一个可用卷都没有时返回 None（由调用方回退系统卷）。
    #[test]
    fn 落位排除x与全不可用() {
        let c = [('X', 64 * GB_), ('C', 64 * GB_)];
        assert_eq!(pick_pagefile_letter('C', 2048, &c, &['C']), None);
    }

    /// 恰好等于需求量算“放得下”；差 1 MB 就算放不下。
    #[test]
    fn 落位边界刚好够() {
        let need = 2048u32;
        let exact = [('D', u64::from(need) * 1024 * 1024)];
        assert_eq!(pick_pagefile_letter('C', need, &exact, &['C']), Some('D'));
        let short = [('D', u64::from(need) * 1024 * 1024 - 1)];
        assert_eq!(pick_pagefile_letter('C', need, &short, &['C']), None);
    }
}
