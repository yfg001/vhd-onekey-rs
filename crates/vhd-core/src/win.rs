//! 极薄 Win32 绑定：只包本工具真正用到的几个 API。
//! 不用 windows-sys / windows crate，避免依赖体积与版本漂移。

#![allow(non_snake_case)]

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path};

const CP_OEMCP: u32 = 1;

#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;

    fn WideCharToMultiByte(
        code_page: u32,
        dw_flags: u32,
        lp_wide_char_str: *const u16,
        cch_wide_char: i32,
        lp_multi_byte_str: *mut u8,
        cb_multi_byte: i32,
        lp_default_char: *const u8,
        lp_used_default_char: *mut i32,
    ) -> i32;

    fn GetVolumeInformationW(
        root: *const u16,
        volume_name: *mut u16,
        volume_name_size: u32,
        serial: *mut u32,
        max_component: *mut u32,
        fs_flags: *mut u32,
        fs_name: *mut u16,
        fs_name_size: u32,
    ) -> i32;

    fn GetDiskFreeSpaceExW(
        dir: *const u16,
        free_to_caller: *mut u64,
        total: *mut u64,
        total_free: *mut u64,
    ) -> i32;

    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
}

/// `MEMORYSTATUSEX`，字段顺序与 winbase.h 一致。
#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

/// 物理内存总量（MB）。页面文件大小按它的一半 ~ 1.5 倍算。
///
/// 不用 wmic：精简过的镜像（比如这个 LTSB 1607）把 wmic 去掉了，PE 里也不一定有。
pub fn total_ram_mb() -> Option<u32> {
    let mut st = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut st) };
    if ok == 0 || st.total_phys == 0 {
        return None;
    }
    Some((st.total_phys / (1024 * 1024)) as u32)
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        token: *mut c_void,
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
}

#[link(name = "version")]
extern "system" {
    fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(file: *const u16, handle: u32, len: u32, data: *mut u8) -> i32;
    fn VerQueryValueW(
        block: *const u8,
        sub_block: *const u16,
        buffer: *mut *mut u8,
        len: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    /// 1 = BIOS，2 = UEFI，0 = 未知
    fn GetFirmwareType(kind: *mut u32) -> i32;
    /// 0 = 未知，2 = 可移动，3 = 固定，4 = 网络，5 = 光驱，6 = 内存盘
    fn GetDriveTypeW(root: *const u16) -> u32;
}

/// 转 UTF-16 并以 NUL 结尾，供 Win32 宽字符 API 使用。
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// 解析外部命令路径。
///
/// 设置 `VHD1K_BIN_DIR` 时，优先使用该目录下的同名程序（自动尝试 `.exe/.cmd/.bat`），
/// 供测试注入假 bcdedit/diskpart；生产环境不设置该变量，按系统 PATH 解析。
pub fn resolve_command(program: &str) -> std::path::PathBuf {
    let Some(dir) = std::env::var_os("VHD1K_BIN_DIR") else {
        return std::path::PathBuf::from(program);
    };
    let name = std::path::Path::new(program);
    let has_ext = name.extension().is_some();
    let candidates: Vec<String> = if has_ext {
        vec![program.to_string()]
    } else {
        vec![
            format!("{program}.exe"),
            format!("{program}.cmd"),
            format!("{program}.bat"),
            program.to_string(),
        ]
    };
    for candidate in candidates {
        let p = std::path::Path::new(&dir).join(candidate);
        if p.is_file() {
            return p;
        }
    }
    std::path::PathBuf::from(program)
}

/// 捕获外部命令输出的统一出口。
///
/// `stdin` 为 `Some` 时写入子进程标准输入（用于 diskpart 脚本等短输入）。需要逐行流式
/// 读取长输出的调用方仍可自行 `spawn`，但“起哪个程序”应走 [`resolve_command`]。
pub fn run_capture(
    program: &str,
    args: &[&str],
    stdin: Option<&str>,
) -> std::io::Result<std::process::Output> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let path = resolve_command(program);
    let via_shell = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "cmd" | "bat"))
        .unwrap_or(false);
    let mut cmd = if via_shell {
        let mut c = Command::new("cmd.exe");
        c.arg("/C").arg(&path);
        c
    } else {
        Command::new(&path)
    };
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    if let Some(input) = stdin {
        if let Some(mut sin) = child.stdin.take() {
            // 这里的输入都是 KB 级脚本；长输入且子进程同时大量输出时不能这样同步写，
            // 那种调用方应保留自己的流式实现。
            let _ = sin.write_all(input.as_bytes());
        }
    }
    child.wait_with_output()
}

/// 用指定代码页解码；解不出来返回 None。
fn decode_cp(bytes: &[u8], cp: u32) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let need = MultiByteToWideChar(
            cp,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if need <= 0 {
            return None;
        }
        let mut buf = vec![0u16; need as usize];
        let wrote = MultiByteToWideChar(
            cp,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            need,
        );
        if wrote <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..wrote as usize]))
    }
}

/// 给一段解码结果打分：汉字多、可见字符多的得分高；替换符、控制符、
/// 以及「GBK 字节被当成 437 解出来」常见的制表符/重音字符扣分。
fn text_score(s: &str) -> i32 {
    let mut n = 0i32;
    for c in s.chars() {
        let u = c as u32;
        n += if (0x4E00..=0x9FFF).contains(&u) || (0x3400..=0x4DBF).contains(&u) {
            3
        } else if (0x3000..=0x303F).contains(&u) || (0xFF00..=0xFFEF).contains(&u) {
            2
        } else if u == 0xFFFD {
            -8
        } else if (u < 0x20 && c != '\r' && c != '\n' && c != '\t') || (0x7F..=0x9F).contains(&u) {
            -6
        } else if (0x2500..=0x257F).contains(&u) {
            -2
        } else if (0xA0..=0xFF).contains(&u) {
            -1
        } else {
            1
        };
    }
    n
}

/// 解码子进程输出。
///
/// 原来是写死按 `CP_OEMCP` 解，在「英文内核 PE + chcp 936」这种组合里会整段乱码
/// （OEMCP 报 437，diskpart/dism 实际吐 936 字节）。现在改成：先认 UTF-8，
/// 再枚举 OEMCP / ACP / 936 / 437 各解一遍，按「汉字与可读字符占比」挑最像的那个。
pub fn oem_to_string(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // 纯 ASCII 无论哪个代码页都一样，直接过
    if bytes.iter().all(|b| *b < 0x80) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    // 已经是 UTF-8 就别再转一层
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    const CP_ACP: u32 = 0;
    let candidates = [CP_OEMCP, CP_ACP, 936u32, 437u32];
    let mut best: Option<String> = None;
    let mut best_score = i32::MIN;
    let mut seen: Vec<String> = Vec::new();
    for cp in candidates {
        let Some(s) = decode_cp(bytes, cp) else { continue };
        if seen.contains(&s) {
            continue;
        }
        let sc = text_score(&s);
        if sc > best_score {
            best_score = sc;
            best = Some(s.clone());
        }
        seen.push(s);
    }
    match best {
        Some(s) => s,
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}
/// 按 OEM 代码页（中文系统为 936）编码，供写进 diskpart 之类的控制台子进程 stdin。
///
/// diskpart 读 stdin 时按控制台代码页解释，直接写 UTF-8 字节的话，路径里只要有中文
/// （例如 `D:\虚拟磁盘\win.vhdx`）就会被解成乱码，create vdisk 必定失败。
pub fn string_to_oem(s: &str) -> Vec<u8> {
    if s.is_ascii() {
        return s.as_bytes().to_vec();
    }
    let wide_s: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let need = WideCharToMultiByte(
            CP_OEMCP,
            0,
            wide_s.as_ptr(),
            wide_s.len() as i32,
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
            CP_OEMCP,
            0,
            wide_s.as_ptr(),
            wide_s.len() as i32,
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

/// 是否真的拿到了提权令牌（UAC 已提升）。
///
/// 不能用 `IsUserAnAdmin()`：UAC 过滤令牌里 Administrators 是 deny-only，
/// 它照样返回 TRUE，于是“普通双击启动的管理员账户”会被误判成已提权，
/// 接着 bcdedit / diskpart 全报“拒绝访问”。这里查 TokenElevation，才是准的。
pub fn is_admin() -> bool {
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), 0x0008 /* TOKEN_QUERY */, &mut token) == 0 {
            return false;
        }
        let mut elevated: u32 = 0;
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            20, /* TokenElevation */
            &mut elevated as *mut u32 as *mut c_void,
            4,
            &mut ret,
        );
        CloseHandle(token);
        ok != 0 && elevated != 0
    }
}

/// 以管理员身份重新启动当前程序（UAC 提权），保留原来的命令行参数。
/// 返回 true 表示用户已同意并成功拉起新进程。
pub fn relaunch_as_admin() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    // 带空格的参数必须加引号，否则 ShellExecuteW 会把一个路径拆成两截。
    let args: Vec<String> = std::env::args()
        .skip(1)
        .map(|a| {
            if a.contains(' ') && !a.starts_with('"') {
                format!("\"{a}\"")
            } else {
                a
            }
        })
        .collect();
    let params = args.join(" ");
    let verb = wide("runas");
    let file = wide(exe.as_os_str());
    let params_w = wide(&params);
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params_w.as_ptr(),
            std::ptr::null(),
            1, /* SW_SHOWNORMAL */
        ) > 32
    }
}

/// 取路径所在卷的设备根，例如 `D:\dir\a.vhdx` -> `D:\`。
pub fn volume_root(path: &Path) -> Option<String> {
    let mut comps = path.components();
    match comps.next()? {
        Component::Prefix(p) => {
            let s = p.as_os_str().to_string_lossy().to_string();
            Some(format!("{}\\", s))
        }
        _ => None,
    }
}

/// 把卷根/卷路径规范化成可发送磁盘 IOCTL 的**卷设备名**。
///
/// `CreateFileW("D:\\")` 打开的是根目录句柄：不带
/// `FILE_FLAG_BACKUP_SEMANTICS` 时会直接失败（实测 ERROR_PATH_NOT_FOUND=3）；
/// 即便带备份标志打开目录，对目录句柄发送
/// `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` /
/// `IOCTL_DISK_GET_PARTITION_INFO_EX` 仍会得到
/// `ERROR_INVALID_PARAMETER`(87)。磁盘 extents 必须发给卷设备：
/// 盘符统一成 `\\.\X:`，卷 GUID 目录去掉结尾反斜杠得到
/// `\\?\Volume{GUID}` 设备接口。
pub fn volume_device_name(vol: &str) -> String {
    let s = vol.trim_end_matches(['\\', '/']);
    let b = s.as_bytes();
    if b.len() >= 2
        && b[b.len() - 1] == b':'
        && b[b.len() - 2].is_ascii_alphabetic()
    {
        let letter = b[b.len() - 2] as char;
        return format!(r"\\.\{letter}:");
    }
    s.to_string()
}

#[derive(Debug, Clone)]
pub struct VolumeInfo {
    pub root: String,
    pub fs_name: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

pub fn volume_info(root: &str) -> Option<VolumeInfo> {
    let wroot = wide(root);
    unsafe {
        let mut fs_buf = [0u16; 32];
        let mut serial = 0u32;
        let mut max_comp = 0u32;
        let mut flags = 0u32;
        let ok = GetVolumeInformationW(
            wroot.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            &mut max_comp,
            &mut flags,
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        );
        if ok == 0 {
            return None;
        }
        let n = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
        let fs_name = String::from_utf16_lossy(&fs_buf[..n]);

        let mut free_to_caller = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        let ok2 = GetDiskFreeSpaceExW(
            wroot.as_ptr(),
            &mut free_to_caller,
            &mut total,
            &mut total_free,
        );
        if ok2 == 0 {
            return None;
        }
        Some(VolumeInfo {
            root: root.to_string(),
            fs_name,
            total_bytes: total,
            free_bytes: total_free,
        })
    }
}
/// 读 PE 文件的版本号，形如 `10.0.26100.1742`。
/// 用来判断某个 Windows 目录到底是 Win10 还是 Win11，比解析注册表轻得多。
pub fn file_version(path: &Path) -> Option<String> {
    let wpath = wide(path);
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(wpath.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(wpath.as_ptr(), 0, size, data.as_mut_ptr()) == 0 {
            return None;
        }

        // 优先取字符串表里的 ProductVersion：
        // ntoskrnl.exe 的 VS_FIXEDFILEINFO 恒为 6.2.xxxx，只有字符串表才写着 10.0.2xxxx。
        let mut trans: *mut u8 = std::ptr::null_mut();
        let mut trans_len = 0u32;
        let sub_trans = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(data.as_ptr(), sub_trans.as_ptr(), &mut trans, &mut trans_len) != 0
            && !trans.is_null()
            && trans_len >= 4
        {
            let lang = std::ptr::read_unaligned(trans as *const u16);
            let cp = std::ptr::read_unaligned(trans.add(2) as *const u16);
            let key = wide(format!(
                "\\StringFileInfo\\{lang:04x}{cp:04x}\\ProductVersion"
            ));
            let mut buf: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            if VerQueryValueW(data.as_ptr(), key.as_ptr(), &mut buf, &mut len) != 0
                && !buf.is_null()
                && len > 1
            {
                let raw = std::slice::from_raw_parts(buf as *const u16, len as usize);
                let n = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                let s = String::from_utf16_lossy(&raw[..n]).trim().to_string();
                if s.split('.').count() >= 3 {
                    return Some(s);
                }
            }
        }

        let sub = wide("\\");
        let mut buf: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(
            data.as_ptr(),
            sub.as_ptr(),
            &mut buf,
            &mut len,
        ) == 0
            || buf.is_null()
            || len < 16
        {
            return None;
        }
        // VS_FIXEDFILEINFO：dwFileVersionMS 在偏移 8，dwFileVersionLS 在偏移 12
        let ms = std::ptr::read_unaligned(buf.add(8) as *const u32);
        let ls = std::ptr::read_unaligned(buf.add(12) as *const u32);
        let major = ms >> 16;
        let minor = ms & 0xFFFF;
        let build = ls >> 16;
        let rev = ls & 0xFFFF;
        Some(if rev == 0 {
            format!("{major}.{minor}.{build}")
        } else {
            format!("{major}.{minor}.{build}.{rev}")
        })
    }
}

/// 当前固件是 BIOS 还是 UEFI。
pub fn is_uefi() -> bool {
    unsafe {
        let mut kind = 0u32;
        if GetFirmwareType(&mut kind) == 0 {
            return false;
        }
        kind == 2
    }
}

/// 固件类型的三态版：`Some(true)` = UEFI，`Some(false)` = BIOS，`None` = 问不到。
///
/// 为什么不用 [`is_uefi`] 的二值版：它把「问不到」也当成 BIOS，
/// 在早期 PE 里（kernel32 没有 GetFirmwareType）会把 UEFI 机器判成 BIOS。
pub fn firmware_type() -> Option<bool> {
    unsafe {
        let mut kind = 0u32;
        if GetFirmwareType(&mut kind) == 0 {
            return None;
        }
        match kind {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
}

/// 驱动器类型（`GetDriveTypeW` 原值）：2 = 可移动，3 = 固定，5 = 光驱，0 = 拿不到。
pub fn drive_type_enum(root: &str) -> u32 {
    let w = wide(root);
    unsafe { GetDriveTypeW(w.as_ptr()) }
}

/// 这个卷是不是可移动介质（U 盘 / 移动硬盘）。拿不到类型时按「不可移动」处理。
pub fn is_removable(root: &str) -> bool {
    drive_type_enum(root) == 2
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        key: *mut c_void,
        sub: *const u16,
        options: u32,
        sam: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegCloseKey(key: *mut c_void) -> i32;
}

/// HKLM 下某个键能不能打开（存在且可读）。
pub fn reg_key_exists(sub: &str) -> bool {
    reg_open(sub).is_some()
}

fn reg_open(sub: &str) -> Option<*mut c_void> {
    const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002u32 as isize as *mut c_void;
    const KEY_READ: u32 = 0x2_0019;
    let w = wide(sub);
    let mut h: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, w.as_ptr(), 0, KEY_READ, &mut h) };
    if rc != 0 {
        return None;
    }
    Some(h)
}

extern "system" {
    fn RegQueryValueExW(
        key: *mut c_void,
        value_name: *const u16,
        reserved: *mut u32,
        ty: *mut u32,
        data: *mut u8,
        cb: *mut u32,
    ) -> i32;
}

/// 读 HKLM 下某个 `REG_DWORD`（审查报告 R-05：不再解析 `reg.exe` 的中文输出）。
///
/// 键或值不存在、类型不是 `REG_DWORD` 一律返回 `None`。
pub fn reg_get_dword(sub: &str, name: &str) -> Option<u32> {
    const REG_DWORD: u32 = 4;
    let h = reg_open(sub)?;
    let wname = wide(name);
    let mut ty = 0u32;
    let mut data = [0u8; 4];
    let mut cb = data.len() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            h,
            wname.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            data.as_mut_ptr(),
            &mut cb,
        )
    };
    unsafe { RegCloseKey(h) };
    if rc != 0 || ty != REG_DWORD || cb < 4 {
        return None;
    }
    Some(u32::from_le_bytes(data))
}

/// 当前是不是跑在 WinPE 里。
///
/// 判据：`HKLM\SYSTEM\CurrentControlSet\Control\MiniNT` 存在。PE 专用的键，
/// 正常系统没有它。用它区分「PE 里的 X: 内存盘」和「真正的 Windows 安装」——
/// 2026-12-18 虚拟机 PE 的验证报告把 X: 当成一个 Windows 安装列了出来。
pub fn is_pe() -> bool {
    reg_key_exists(r"SYSTEM\CurrentControlSet\Control\MiniNT")
}

/// 当前运行系统的盘符（PE 里通常是 X: 内存盘）。
pub fn system_drive() -> Option<char> {
    std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.chars().next())
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase())
}

/// `SYSTEMTIME`（UTC/本地通用布局）。
#[repr(C)]
#[derive(Default)]
struct SystemTimeW {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(out: *mut SystemTimeW);
}

/// 本地时间戳 `20261218-0945`，用作备份目录 / 文件名后缀。
///
/// 不用 chrono：`GetLocalTime` 一行就够，且 PE 里没有时区数据的坑。
pub fn local_stamp() -> String {
    let mut st = SystemTimeW::default();
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}",
        st.year, st.month, st.day, st.hour, st.minute
    )
}

// ------------------------------------------------------------ 卷枚举（不需要盘符）

#[link(name = "kernel32")]
extern "system" {
    fn FindFirstVolumeW(buf: *mut u16, len: u32) -> *mut c_void;
    fn FindNextVolumeW(handle: *mut c_void, buf: *mut u16, len: u32) -> i32;
    fn FindVolumeClose(handle: *mut c_void) -> i32;
    fn GetVolumePathNamesForVolumeNameW(
        name: *const u16,
        buf: *mut u16,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
}

/// 一个卷（`\\?\Volume{...}\`），mount point 里可能一个盘符都没有。
#[derive(Clone, Debug)]
pub struct VolumeEntry {
    /// `\\?\Volume{guid}\`
    pub guid: String,
    pub fs: String,
    /// 挂到该卷的盘符（ESP 正常是空的）
    pub letters: Vec<char>,
}

/// 枚举本机所有卷。关键：ESP 一般没有盘符，只有这条路径能看见它。
pub fn volumes() -> Vec<VolumeEntry> {
    let mut out = Vec::new();
    let mut buf = [0u16; 1024];
    unsafe {
        let handle = FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32);
        if handle.is_null() || handle as isize == -1 {
            return out;
        }
        loop {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
            if n > 0 {
                let guid = String::from_utf16_lossy(&buf[..n]);
                // 卷 GUID 后面必须带反斜杠，GetVolumeInformationW 才认
                let root = if guid.ends_with('\\') {
                    guid
                } else {
                    format!("{guid}\\")
                };
                if let Some(info) = volume_info(&root) {
                    out.push(VolumeEntry {
                        guid: root.clone(),
                        fs: info.fs_name,
                        letters: mount_letters(&root),
                    });
                }
            }
            if FindNextVolumeW(handle, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                break;
            }
        }
        FindVolumeClose(handle);
    }
    out
}

/// 卷 GUID -> 挂载点里有哪些盘符（`\` 是根挂载，忽略）。
fn mount_letters(root: &str) -> Vec<char> {
    let wroot = wide(root);
    let mut buf = vec![0u16; 1024];
    let mut ret = 0u32;
    unsafe {
        if GetVolumePathNamesForVolumeNameW(
            wroot.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut ret,
        ) == 0
        {
            return Vec::new();
        }
    }
    let mut out = Vec::new();
    for part in buf.split(|&c| c == 0) {
        if part.len() < 2 {
            continue;
        }
        let s = String::from_utf16_lossy(part);
        let mut chars = s.chars();
        if let (Some(letter), Some(':')) = (chars.next(), chars.next()) {
            if letter.is_ascii_alphabetic() {
                out.push(letter.to_ascii_uppercase());
            }
        }
    }
    out
}

// ------------------------------------------------------------ 卷挂载（给 ESP 临时挂盘符）

#[link(name = "kernel32")]
extern "system" {
    fn SetVolumeMountPointW(mount_point: *const u16, volume: *const u16) -> i32;
}

/// 把卷挂到盘符（`S:\`）。不需要 diskpart，卷 GUID 直接可用。
pub fn mount_volume_to_letter(volume: &str, letter: char) -> bool {
    let mp = format!("{letter}:\\");
    unsafe { SetVolumeMountPointW(wide(&mp).as_ptr(), wide(volume).as_ptr()) != 0 }
}

/// 从 `preferred` 往后找一个没被占用的盘符。
pub fn free_letter(preferred: char) -> Option<char> {
    let mut l = preferred.to_ascii_uppercase();
    for _ in 0..26 {
        if !Path::new(&format!("{l}:\\")).exists() {
            return Some(l);
        }
        l = if l >= 'Z' { 'A' } else { (l as u8 + 1) as char };
    }
    None
}

// ------------------------------------------------------------ GPT 分区类型判定

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        sa: *mut c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    fn DeviceIoControl(
        handle: *mut c_void,
        code: u32,
        in_buf: *mut c_void,
        in_size: u32,
        out_buf: *mut c_void,
        out_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

const FILE_SHARE_ALL: u32 = 0x1 | 0x2;
const OPEN_EXISTING: u32 = 3;
/// IOCTL_DISK_GET_PARTITION_INFO_EX
const IOCTL_GET_PARTITION_INFO_EX: u32 = 0x0007_0048;
/// IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS
const IOCTL_VOLUME_GET_DISK_EXTENTS: u32 = 0x0056_0000;

/// ESP（EFI 系统分区）的 GPT 分区类型 GUID。
pub const GPT_ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

/// 卷所在分区信息，全从卷句柄的 IOCTL 拿，不需要盘符、不需要 diskpart。
#[derive(Clone, Debug)]
pub struct PartitionInfo {
    /// 分区表是 GPT（否则 MBR）
    pub gpt: bool,
    /// GPT 分区类型 GUID，形如 `c12a7328-f81f-11d2-ba4b-00a0c93ec93b`
    pub type_guid: String,
    pub partition_number: u32,
    /// 物理磁盘号
    pub disk_number: u32,
}

fn guid_string(b: &[u8]) -> String {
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

/// 打开卷 GUID 拿到分区类型。无权限或不是固定磁盘时返回 None。
pub fn partition_info(vol_root: &str) -> Option<PartitionInfo> {
    // 必须用卷设备句柄；直接打开 `X:\` 目录拿不到磁盘 extents（见 volume_device_name）。
    let device = volume_device_name(vol_root);
    let wpath = wide(&device);
    unsafe {
        // 先用 FILE_READ_ATTRIBUTES 打开；部分系统上 0 访问会被拒
        let mut h = std::ptr::null_mut();
        for access in [0x0080u32, 0u32] {
            h = CreateFileW(
                wpath.as_ptr(),
                access,
                FILE_SHARE_ALL,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if !h.is_null() && h as isize != -1 {
                break;
            }
        }
        if h.is_null() || h as isize == -1 {
            return None;
        }

        // PARTITION_INFORMATION_EX 布局（x64）：
        // 0:PartitionStyle(u32) 4:对齐填充 8..120:MBR/GPT 联合体
        //   GPT 分支：8:PartitionType 24:PartitionId 40:Attributes 48:Name[36]
        // 120:StartingOffset 128:PartitionLength 136:PartitionNumber
        // 以前把 PartitionNumber 读到偏移 24，实际读到的是 GPT 的 PartitionId 头 4 字节，
        // 显示出来的“分区号”是一串随机数。
        let mut buf = [0u8; 0x98];
        let mut ret = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_GET_PARTITION_INFO_EX,
            std::ptr::null_mut(),
            0,
            buf.as_mut_ptr() as *mut c_void,
            buf.len() as u32,
            &mut ret,
            std::ptr::null_mut(),
        );
        if ok == 0 {
            CloseHandle(h);
            return None;
        }
        let style = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let gpt = style == 1;
        let type_guid = if gpt { guid_string(&buf[8..24]) } else { String::new() };
        let part_no = u32::from_le_bytes([buf[136], buf[137], buf[138], buf[139]]);

        // VOLUME_DISK_EXTENTS：0:NumberOfDiskExtents(u32) 4:填充 8:DISK_EXTENT[0]
        //   DISK_EXTENT = 8:DiskNumber(u32) 16:StartingOffset 24:ExtentLength
        // 以前读偏移 0，拿到的是“扩展数量”（通常是 1），所以磁盘号永远是 1。
        let mut ext = [0u8; 128];
        let mut ret2 = 0u32;
        let disk_no = if DeviceIoControl(
            h,
            IOCTL_VOLUME_GET_DISK_EXTENTS,
            std::ptr::null_mut(),
            0,
            ext.as_mut_ptr() as *mut c_void,
            ext.len() as u32,
            &mut ret2,
            std::ptr::null_mut(),
        ) != 0
        {
            u32::from_le_bytes([ext[8], ext[9], ext[10], ext[11]])
        } else {
            u32::MAX
        };
        CloseHandle(h);

        Some(PartitionInfo {
            gpt,
            type_guid,
            partition_number: part_no,
            disk_number: disk_no,
        })
    }
}

// ------------------------------------------------------------ UEFI 固件变量（NVRAM）

#[link(name = "advapi32")]
extern "system" {
    fn GetFirmwareEnvironmentVariableExW(
        name: *const u16,
        guid: *const u16,
        buffer: *mut u8,
        size: u32,
        attributes: *mut u32,
    ) -> u32;
    fn SetFirmwareEnvironmentVariableExW(
        name: *const u16,
        guid: *const u16,
        buffer: *const u8,
        size: u32,
        attributes: u32,
    ) -> i32;
    fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut i64) -> i32;
    fn AdjustTokenPrivileges(
        token: *mut c_void,
        disable_all: i32,
        new_state: *const u8,
        len: u32,
        prev: *mut u8,
        ret_len: *mut u32,
    ) -> i32;
}

const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
const TOKEN_QUERY: u32 = 0x0008;
const SE_PRIVILEGE_ENABLED: u32 = 0x0002;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// 打开 `SeSystemEnvironmentPrivilege`。读 UEFI 变量必须，管理员才有。
pub fn enable_firmware_privilege() -> bool {
    enable_privilege("SeSystemEnvironmentPrivilege")
}

/// 打开任意一个特权（LoadKey/UnloadKey 需要 `SeRestorePrivilege` + `SeBackupPrivilege`）。
pub fn enable_privilege(name: &str) -> bool {
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return false;
        }
        let mut luid = 0i64;
        if LookupPrivilegeValueW(
            std::ptr::null(),
            wide(name).as_ptr(),
            &mut luid,
        ) == 0
        {
            CloseHandle(token);
            return false;
        }
        // TOKEN_PRIVILEGES: DWORD PrivilegeCount + LUID_AND_ATTRIBUTES[1]
        let mut state = [0u8; 16];
        state[0..4].copy_from_slice(&1u32.to_le_bytes());
        state[4..12].copy_from_slice(&luid.to_le_bytes());
        state[12..16].copy_from_slice(&SE_PRIVILEGE_ENABLED.to_le_bytes());
        let ok = AdjustTokenPrivileges(
            token,
            0,
            state.as_ptr(),
            state.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        // 关键：AdjustTokenPrivileges 即使“没赋上”也返回 TRUE，
        // 只有 GetLastError()==ERROR_NOT_ALL_ASSIGNED(1300) 才说明真的没拿到该特权。
        // 不看这个的话，非提权进程也会以为拿到权限，后面读变量一律失败却报不出原因。
        let assigned = GetLastError() == 0;
        CloseHandle(token);
        ok != 0 && assigned
    }
}

/// EFI 全局变量命名空间 GUID 的 UTF-16 形式。
fn efi_global_guid() -> Vec<u16> {
    wide("{8BE4DF61-93CA-11D2-AA0D-00E098032B8C}")
}

/// 读一个 UEFI 变量，返回原始字节；不存在或没权限返回 None。
pub fn read_firmware_variable(name: &str) -> Option<Vec<u8>> {
    let wname = wide(name);
    let wguid = efi_global_guid();
    unsafe {
        let mut size = GetFirmwareEnvironmentVariableExW(
            wname.as_ptr(),
            wguid.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
        );
        if size == 0 {
            let err = GetLastError();
            if err != ERROR_INSUFFICIENT_BUFFER {
                return None;
            }
            // 有些固件空缓冲区返回 0 但真值确实存在，用大缓冲再试一次
            size = 4096;
        }
        let mut buf = vec![0u8; size as usize];
        let got = GetFirmwareEnvironmentVariableExW(
            wname.as_ptr(),
            wguid.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
        );
        if got == 0 {
            return None;
        }
        buf.truncate(got as usize);
        Some(buf)
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

/// 最近一次 Win32 错误码，写/删固件变量失败时用于给出具体原因。
pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// 把常见错误码翻成人话。
pub fn explain_error(code: u32) -> String {
    match code {
        5 => "拒绝访问（ERROR_ACCESS_DENIED）：没以管理员运行，或固件/安全策略不允许写该变量"
            .to_string(),
        87 => "参数错误（ERROR_INVALID_PARAMETER）：固件不接受这个变量长度或属性".to_string(),
        1168 => "找不到元素（ERROR_NOT_FOUND）：该固件变量不存在".to_string(),
        1314 => "缺少特权（ERROR_PRIVILEGE_NOT_HELD）：SeSystemEnvironmentPrivilege 没拿到"
            .to_string(),
        c => format!("Win32 错误 {c}"),
    }
}

/// Boot#### / BootOrder 这类变量的属性：NON_VOLATILE | BOOTSERVICE_ACCESS | RUNTIME_ACCESS
const EFI_VAR_ATTRS: u32 = 0x7;

/// 写一个 UEFI 变量。需要 `SeSystemEnvironmentPrivilege`（管理员）。
pub fn write_firmware_variable(name: &str, data: &[u8]) -> bool {
    let wname = wide(name);
    let wguid = efi_global_guid();
    unsafe {
        SetFirmwareEnvironmentVariableExW(
            wname.as_ptr(),
            wguid.as_ptr(),
            data.as_ptr(),
            data.len() as u32,
            EFI_VAR_ATTRS,
        ) != 0
    }
}

/// 删除一个 UEFI 变量：按 UEFI 规范，长度传 0 即为删除。
///
/// 注意：buffer 不能传 NULL。Win32 层会先校验缓冲区指针，
/// NULL + size 0 在很多 Windows 版本上直接返回 ERROR_INVALID_PARAMETER，
/// 看起来就像“固件不允许删除”。传一个 1 字节的哑缓冲、size 传 0 才稳。
pub fn delete_firmware_variable(name: &str) -> bool {
    let wname = wide(name);
    let wguid = efi_global_guid();
    let dummy: [u8; 1] = [0];
    unsafe {
        if SetFirmwareEnvironmentVariableExW(
            wname.as_ptr(),
            wguid.as_ptr(),
            dummy.as_ptr(),
            0,
            EFI_VAR_ATTRS,
        ) != 0
        {
            return true;
        }
        // 少数实现反过来认 NULL，退化再试一次
        SetFirmwareEnvironmentVariableExW(
            wname.as_ptr(),
            wguid.as_ptr(),
            std::ptr::null(),
            0,
            EFI_VAR_ATTRS,
        ) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GBK 的「磁盘」四个字节。以前按 CP_OEMCP=437 解会变成 `´ÅÅÌ`，
    /// 精简 PE 里整个日志框都是这种乱码。现在必须解回中文。
    #[test]
    fn gbk_bytes_decode_to_chinese() {
        let bytes = [0xB4u8, 0xC5, 0xC5, 0xCC];
        assert_eq!(oem_to_string(&bytes), "磁盘");
    }

    /// 子进程偶尔直接吐 UTF-8，不能再按 936 转一层。
    #[test]
    fn utf8_bytes_are_kept() {
        assert_eq!(oem_to_string("磁盘 应用映像".as_bytes()), "磁盘 应用映像");
    }

    /// 纯 ASCII 走快速通道，内容一字不改。
    #[test]
    fn ascii_passthrough() {
        assert_eq!(oem_to_string(b"100.0%, done"), "100.0%, done");
    }

    /// 空输入不能 panic。
    #[test]
    fn empty_is_empty() {
        assert_eq!(oem_to_string(&[]), "");
    }

    /// 打分函数方向要对：中文 > 乱码。
    #[test]
    fn score_prefers_chinese() {
        assert!(text_score("磁盘") > text_score("´ÅÅÌ"));
    }

    /// 0.6.57：卷根/卷 GUID 必须规范化成卷设备名，否则磁盘 IOCTL 拿不到盘号。
    #[test]
    fn volume_device_name_normalizes_roots() {
        assert_eq!(volume_device_name(r"D:\"), r"\\.\D:");
        assert_eq!(volume_device_name("D:"), r"\\.\D:");
        assert_eq!(volume_device_name(r"\\?\D:\"), r"\\.\D:");
        assert_eq!(volume_device_name(r"\\.\D:"), r"\\.\D:");
        assert_eq!(volume_device_name(r"\\.\d:"), r"\\.\d:");

        let guid_dir = r"\\?\Volume{1ce96f8e-0000-0000-0000-100000000000}\";
        let guid_dev = r"\\?\Volume{1ce96f8e-0000-0000-0000-100000000000}";
        assert_eq!(volume_device_name(guid_dir), guid_dev);
        assert_eq!(volume_device_name(guid_dev), guid_dev);
    }

    /// 真实卷 IO 依赖系统与权限，默认不跑；手动：
    /// `cargo test -p vhd-core partition_info_real_volume -- --ignored --nocapture`
    #[test]
    #[ignore = "需要真实固定卷与查询权限"]
    fn partition_info_real_volume_reports_disk_number() {
        let info = partition_info("C:\\").expect("系统卷设备应能打开");
        assert_ne!(info.disk_number, u32::MAX);
    }
}

// ------------------------------------------------------------ ISO 挂载（VirtDisk API，不依赖 PowerShell）

// 2026-12-17 现场：旧机器（i5 六代，原 Win7）用一个精简 PE 引导，里面**没有 PowerShell**。
// 老实现挂 ISO 走 `powershell -Command Mount-DiskImage`，于是 `[失败] 无法调用 PowerShell：
// program not found`，原版 Windows ISO 里的 install.esd 读不出来，只能先解压再用。
//
// 现在改用 Windows 自带的 VirtDisk API：`VIRTUAL_STORAGE_TYPE_DEVICE_ISO`（设备类型 2）
// + `OpenVirtualDisk` + `AttachVirtualDisk`，全程 Win32 调用，PE 里有 virtdisk.dll 就能用。
// PowerShell 只留作兜底（万一 virtdisk 这条路被 PE 裁过）。

const ISO_DEVICE_ID: u32 = 2;
const VIRTUAL_DISK_ACCESS_ATTACH_RO: u32 = 0x0001_0000;
const ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY: u32 = 0x0000_0001;
const ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME: u32 = 0x0000_0004;
const OPEN_VIRTUAL_DISK_VERSION_1: u32 = 1;

#[repr(C)]
struct VirtualStorageType {
    device_id: u32,
    /// `VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT` = {ec984aec-a0f9-47e9-901f-71415a66345b}
    vendor_id: [u8; 16],
}

#[repr(C)]
struct OpenVirtualDiskParameters {
    version: u32,
    rw_depth: u32,
}

#[link(name = "virtdisk")]
extern "system" {
    fn OpenVirtualDisk(
        storage: *const VirtualStorageType,
        path: *const u16,
        access: u32,
        open_flags: u32,
        params: *mut OpenVirtualDiskParameters,
        handle: *mut *mut c_void,
    ) -> i32;
    fn AttachVirtualDisk(
        handle: *mut c_void,
        security: *const c_void,
        flags: u32,
        provider: u32,
        params: *const c_void,
        overlapped: *const c_void,
    ) -> i32;
    fn DetachVirtualDisk(handle: *mut c_void, flags: u32, provider: u32) -> i32;
}

fn iso_storage_type() -> VirtualStorageType {
    VirtualStorageType {
        device_id: ISO_DEVICE_ID,
        vendor_id: [
            0xEC, 0x98, 0x4A, 0xEC, 0xF9, 0xA0, 0xE9, 0x47, 0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66,
            0x34, 0x5B,
        ],
    }
}

/// 打开 ISO（只读）。成功返回句柄，失败返回 Win32 错误码。
fn open_iso(iso: &Path) -> Result<*mut c_void, u32> {
    let st = iso_storage_type();
    let wpath = wide(iso);
    let mut params = OpenVirtualDiskParameters {
        version: OPEN_VIRTUAL_DISK_VERSION_1,
        rw_depth: 0,
    };
    let mut h: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        OpenVirtualDisk(
            &st,
            wpath.as_ptr(),
            VIRTUAL_DISK_ACCESS_ATTACH_RO,
            0,
            &mut params,
            &mut h,
        )
    };
    if rc != 0 || h.is_null() {
        Err(rc as u32)
    } else {
        Ok(h)
    }
}

/// 挂载 ISO 并等它拿到盘符（最多约 6 秒）。
///
/// 盘符来源两条路：Windows 自己分（正常情况）；没分就自己从卷列表里认出新增的那个卷，
/// 用 `SetVolumeMountPointW` 挂到 `Y:` 这类空闲盘符上。
pub fn mount_iso(iso: &Path) -> Result<char, String> {
    if !iso.is_file() {
        return Err(format!("找不到 ISO：{}", iso.display()));
    }
    let before: Vec<String> = volumes().into_iter().map(|v| v.guid).collect();
    let handle = open_iso(iso).map_err(|rc| {
        format!(
            "VirtDisk 打不开这个 ISO（错误码 {rc}：{}）",
            explain_error(rc)
        )
    })?;
    let att = unsafe {
        AttachVirtualDisk(
            handle,
            std::ptr::null(),
            ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME,
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    unsafe { CloseHandle(handle) };
    if att != 0 {
        return Err(format!(
            "挂载 ISO 失败（错误码 {att}：{}）",
            explain_error(att as u32)
        ));
    }
    // 审查报告 R-08：原来固定等 6 秒（24×250ms）。机械盘上盘符出现常要 8～12 秒，
    // 6 秒就判失败会让用户以为 ISO 坏了。改成最长 15 秒，并区分“卷出现但没盘符”
    // 和“卷压根没出现”，各自给出能手动补救的做法。
    let mut seen_no_letter = false;
    for _ in 0..60 {
        let now = volumes();
        if let Some(v) = now.into_iter().find(|v| !before.contains(&v.guid)) {
            if let Some(l) = v.letters.first() {
                return Ok(*l);
            }
            seen_no_letter = true;
            if let Some(l) = free_letter('Y') {
                if mount_volume_to_letter(&v.guid, l) {
                    return Ok(l);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if seen_no_letter {
        Err("ISO 已挂上，但 15 秒内没能给它分配盘符（盘符可能被占满，或卷服务没响应）。\n\
             补救：在资源管理器里双击该 ISO 让它自动挂载，或用 PowerShell 的 Mount-DiskImage，\
             再用 install --source <盘符>:\\sources 指向解开的目录。"
            .to_string())
    } else {
        Err("ISO 挂载命令返回成功，但 15 秒内没看到新卷出现（VirtDisk/存储服务可能没起）。\n\
             补救：确认服务 “Virtual Disk”(vds) 与存储服务在运行，或手动挂载该 ISO 后重试。"
            .to_string())
    }
}

/// 卸载 ISO。
pub fn dismount_iso(iso: &Path) -> Result<(), String> {
    let handle = open_iso(iso).map_err(|rc| {
        format!(
            "VirtDisk 打不开这个 ISO（错误码 {rc}：{}）",
            explain_error(rc)
        )
    })?;
    let rc = unsafe { DetachVirtualDisk(handle, 0, 0) };
    unsafe { CloseHandle(handle) };
    if rc != 0 && rc != 2 {
        // 2 = ERROR_FILE_NOT_FOUND：本来就没挂，当成功
        return Err(format!(
            "卸载 ISO 失败（错误码 {rc}：{}）",
            explain_error(rc as u32)
        ));
    }
    Ok(())
}

#[cfg(test)]
mod iso_type_tests {
    use super::*;

    /// 设备类型必须是 2（ISO）；写成 1 会被当成 VHD 打开，原版 Windows ISO 立刻报参数错误。
    #[test]
    fn iso_device_type_is_two() {
        let st = iso_storage_type();
        assert_eq!(st.device_id, 2);
        assert_eq!(st.vendor_id.len(), 16);
        assert_eq!(&st.vendor_id[..4], &[0xEC, 0x98, 0x4A, 0xEC]);
    }
}