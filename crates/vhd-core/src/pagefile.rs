//! 页面文件（pagefile.sys）配置。
//!
//! 运行时靠注册表里的 REG_MULTI_SZ：
//! `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PagingFiles`
//! 每一项形如 `D:\pagefile.sys 8192 16384`（初始 MB、最大 MB，0 0 表示由系统托管）。
//!
//! 为什么要动它：动态 VHDX 的膨胀很大一部分来自页面文件。把它挪到非系统盘
//! （通常是数据盘 D:），系统盘上的写入量立刻少一大块，压缩差分/父盘才有效果。

use std::ffi::c_void;

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        key: *mut c_void,
        sub: *const u16,
        options: u32,
        sam: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegQueryValueExW(
        key: *mut c_void,
        name: *const u16,
        reserved: *mut u32,
        ty: *mut u32,
        data: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        key: *mut c_void,
        name: *const u16,
        reserved: u32,
        ty: u32,
        data: *const u8,
        len: u32,
    ) -> i32;
    fn RegCloseKey(key: *mut c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002u32 as isize as *mut c_void;
const KEY_READ: u32 = 0x2_0019;
const KEY_WRITE: u32 = 0x2_0006;
const REG_MULTI_SZ: u32 = 7;
const ERROR_FILE_NOT_FOUND: i32 = 2;

// 注册表位置：明文只保留在 tools\gen-obf.ps1 里，二进制中是 XOR 编码后的字节，
// 避免 strings 一扫就知道动的是哪个键（见 crate::obf_data）。
fn subkey() -> String {
    crate::obf::d(&crate::obf_data::REG_SUBKEY)
}

fn value_name() -> String {
    crate::obf::d(&crate::obf_data::REG_VALUE)
}

fn open(write: bool) -> Result<*mut c_void, String> {
    let sub = crate::win::wide(subkey());
    let mut h: *mut c_void = std::ptr::null_mut();
    let sam = if write { KEY_WRITE | KEY_READ } else { KEY_READ };
    let rc = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.as_ptr(), 0, sam, &mut h) };
    if rc != 0 {
        return Err(format!(
            "打开注册表失败（错误码 {rc}），页面文件设置需要管理员权限"
        ));
    }
    Ok(h)
}

/// 读取当前的页面文件配置（原始字符串列表）。
pub fn read_raw() -> Result<Vec<String>, String> {
    let h = open(false)?;
    let name = crate::win::wide(value_name());
    let mut ty = 0u32;
    let mut len = 0u32;
    let rc = unsafe {
        RegQueryValueExW(h, name.as_ptr(), std::ptr::null_mut(), &mut ty, std::ptr::null_mut(), &mut len)
    };
    if rc == ERROR_FILE_NOT_FOUND {
        unsafe { RegCloseKey(h) };
        return Ok(Vec::new());
    }
    if rc != 0 {
        unsafe { RegCloseKey(h) };
        return Err(format!("读取页面文件配置失败（错误码 {rc}）"));
    }
    let mut buf = vec![0u8; len as usize + 2];
    let mut got = len;
    let rc = unsafe {
        RegQueryValueExW(
            h,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            buf.as_mut_ptr(),
            &mut got,
        )
    };
    unsafe { RegCloseKey(h) };
    if rc != 0 {
        return Err(format!("读取页面文件配置失败（错误码 {rc}）"));
    }
    if ty != REG_MULTI_SZ {
        return Err(format!("页面文件配置类型异常（{ty}），不是 REG_MULTI_SZ"));
    }
    let words: Vec<u16> = buf
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for w in words {
        if w == 0 {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(std::char::from_u32(w as u32).unwrap_or('?'));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// 写入页面文件配置。
pub fn write_raw(entries: &[String]) -> Result<(), String> {
    if !crate::win::is_admin() {
        return Err("需要管理员权限才能修改页面文件设置".to_string());
    }
    let h = open(true)?;
    let name = crate::win::wide(value_name());
    let mut data: Vec<u16> = Vec::new();
    for e in entries {
        for ch in e.encode_utf16() {
            data.push(ch);
        }
        data.push(0);
    }
    if data.is_empty() {
        data.push(0);
    }
    data.push(0); // REG_MULTI_SZ 以双 NUL 结尾
    let bytes = data.len() * 2;
    let rc = unsafe {
        RegSetValueExW(
            h,
            name.as_ptr(),
            0,
            REG_MULTI_SZ,
            data.as_ptr() as *const u8,
            bytes as u32,
        )
    };
    unsafe { RegCloseKey(h) };
    if rc != 0 {
        return Err(format!("写入页面文件配置失败（错误码 {rc}）"));
    }
    Ok(())
}

/// 一条页面文件配置的解析结果。
#[derive(Clone, Debug)]
pub struct PfEntry {
    pub path: String,
    pub init_mb: u64,
    pub max_mb: u64,
}

impl PfEntry {
    pub fn letter(&self) -> Option<char> {
        self.path.chars().next().filter(|c| c.is_ascii_alphabetic())
    }
    pub fn is_system_managed(&self) -> bool {
        self.init_mb == 0 && self.max_mb == 0
    }
    pub fn show(&self) -> String {
        if self.is_system_managed() {
            format!("{}（系统托管）", self.path)
        } else {
            format!("{}（{}-{} MB）", self.path, self.init_mb, self.max_mb)
        }
    }
}

fn parse_entry(s: &str) -> PfEntry {
    let mut it = s.split_whitespace();
    let path = it.next().unwrap_or("").to_string();
    let init = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let max = it.next().and_then(|v| v.parse().ok()).unwrap_or(init);
    PfEntry {
        path,
        init_mb: init,
        max_mb: max,
    }
}

/// 当前配置（解析后）。
pub fn current() -> Vec<PfEntry> {
    read_raw()
        .unwrap_or_default()
        .iter()
        .map(|s| parse_entry(s))
        .collect()
}

/// 当前配置的一句话描述，给 GUI 状态行用。
pub fn status_line() -> String {    let v = current();
    if v.is_empty() {
        return "未配置（由系统自动管理，通常就在系统盘）".to_string();
    }
    v.iter()
        .map(|e| e.show())
        .collect::<Vec<_>>()
        .join("；")
}

// ===== 离线系统：PE 里读目标系统的设置 =====
//
// PE 里 HKLM 指向的是 PE 自己的注册表，`status_line()` 读出来的 `X:\pagefile.sys`
// 跟目标系统毫无关系（2026-12-18 虚拟机 PE 的验证报告就是这么写的）。要回答
// “这门系统的页面文件配成什么样”，只能把目标系统的 SYSTEM hive 挂上来再读。

#[link(name = "advapi32")]
extern "system" {
    fn RegLoadKeyW(key: *mut c_void, sub: *const u16, file: *const u16) -> i32;
    // 注意大小写：文档写 RegUnloadKeyW，advapi32.lib 里实际导出的符号是
    // RegUnLoadKeyW（中间那个 L 是大写），不写 link_name 会 LNK2019。
    #[link_name = "RegUnLoadKeyW"]
    fn reg_unload_key_w(key: *mut c_void, sub: *const u16) -> i32;
}

/// 离线 hive 的临时挂载名，用完立刻卸掉
const OFFLINE_HIVE: &str = "VHD1K_OFFLINE";

/// 在某个已挂载的 hive 前缀下读 `PagingFiles`。
fn read_pagingfiles_under(prefix: &str) -> Result<Vec<String>, String> {
    // 先读 Select\Current 找出当前用的是哪个 ControlSet（正常是 1）
    let mut current: u32 = 1;
    let select = crate::win::wide(format!("{prefix}\\Select"));
    let mut h: *mut c_void = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, select.as_ptr(), 0, KEY_READ, &mut h) } == 0 {
        let name = crate::win::wide("Current");
        let mut ty = 0u32;
        let mut buf = [0u8; 4];
        let mut len = 4u32;
        let rc = unsafe {
            RegQueryValueExW(
                h,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        unsafe { RegCloseKey(h) };
        if rc == 0 && len == 4 {
            let v = u32::from_le_bytes(buf);
            if (1..=999).contains(&v) {
                current = v;
            }
        }
    }

    let sub = format!("{prefix}\\ControlSet{current:03}\\Control\\Session Manager\\Memory Management");
    let wsub = crate::win::wide(sub);
    let mut key: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, wsub.as_ptr(), 0, KEY_READ, &mut key) };
    if rc != 0 {
        return Err(format!("打开 ControlSet{current:03} 的 Memory Management 失败（错误码 {rc}）"));
    }
    let name = crate::win::wide(value_name());
    let mut ty = 0u32;
    let mut len = 0u32;
    let rc = unsafe {
        RegQueryValueExW(key, name.as_ptr(), std::ptr::null_mut(), &mut ty, std::ptr::null_mut(), &mut len)
    };
    if rc == ERROR_FILE_NOT_FOUND {
        unsafe { RegCloseKey(key) };
        return Ok(Vec::new());
    }
    if rc != 0 {
        unsafe { RegCloseKey(key) };
        return Err(format!("读取 PagingFiles 长度失败（错误码 {rc}）"));
    }
    let mut buf = vec![0u8; len as usize + 2];
    let mut got = len;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            buf.as_mut_ptr(),
            &mut got,
        )
    };
    unsafe { RegCloseKey(key) };
    if rc != 0 {
        return Err(format!("读取 PagingFiles 失败（错误码 {rc}）"));
    }
    if ty != REG_MULTI_SZ {
        return Err(format!("PagingFiles 类型异常（{ty}）"));
    }
    let words: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for w in words {
        if w == 0 {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(std::char::from_u32(w as u32).unwrap_or('?'));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// 读目标系统（离线）的页面文件配置。`win_root` 形如 `C:\Windows`。
pub fn read_raw_offline(win_root: &std::path::Path) -> Result<Vec<String>, String> {
    let hive = win_root.join("System32").join("config").join("SYSTEM");
    // PE 里跑的是 SYSTEM，本身就是高权限；is_admin 在某些 PE 里判不出来，别拿它拦。
    if !crate::win::is_admin() && !crate::win::is_pe() {
        return Err("读取离线注册表需要管理员权限（挂载别的系统的 SYSTEM 要 SeRestorePrivilege）".to_string());
    }
    match std::fs::metadata(&hive) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err(format!("{} 不是文件", hive.display())),
        Err(e) => {
            // 当前正在运行的系统，那份 SYSTEM 是被锁住的：读得到目录、读不到文件
            let why = if e.kind() == std::io::ErrorKind::PermissionDenied {
                "无权访问（这份注册表可能属于当前正在运行的系统）"
            } else {
                "找不到"
            };
            return Err(format!("{why}离线注册表 {}", hive.display()));
        }
    }
    crate::win::enable_privilege("SeRestorePrivilege");
    crate::win::enable_privilege("SeBackupPrivilege");
    let wname = crate::win::wide(OFFLINE_HIVE);
    // 上次异常退出可能留下同名挂载，先卸掉再挂
    unsafe { reg_unload_key_w(HKEY_LOCAL_MACHINE, wname.as_ptr()) };
    let wfile = crate::win::wide(hive.as_os_str());
    let rc = unsafe { RegLoadKeyW(HKEY_LOCAL_MACHINE, wname.as_ptr(), wfile.as_ptr()) };
    if rc != 0 {
        return Err(format!("挂载离线注册表失败（错误码 {rc}），需要管理员权限"));
    }
    let out = read_pagingfiles_under(OFFLINE_HIVE);
    unsafe { reg_unload_key_w(HKEY_LOCAL_MACHINE, wname.as_ptr()) };
    out
}

/// 目标系统页面文件配置的一句话描述（PE 里用）。
pub fn status_line_offline(win_root: &std::path::Path) -> Result<String, String> {
    let v: Vec<PfEntry> = read_raw_offline(win_root)?
        .iter()
        .map(|s| parse_entry(s))
        .collect();
    if v.is_empty() {
        return Ok("未配置（由系统自动管理，通常就在系统盘）".to_string());
    }
    Ok(v.iter().map(|e| e.show()).collect::<Vec<_>>().join("；"))
}

/// 把页面文件整体挪到指定盘符。
///
/// * `init_mb` / `max_mb`：0 表示交给系统托管
/// * `keep_small_dump`：是否在系统盘留一个很小的页面文件
///   （崩溃转储、内核内存转储需要它；纯日常使用不需要）
pub fn move_to(
    letter: char,
    init_mb: u64,
    max_mb: u64,
    keep_small_dump: bool,
    log: &mut Vec<String>,
) -> Result<(), String> {
    let letter = letter.to_ascii_uppercase();
    let root = format!("{letter}:\\");
    if !std::path::Path::new(&root).exists() {
        return Err(format!("{root} 不存在，无法把页面文件放到这里"));
    }

    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let sys_letter = system_drive.chars().next().unwrap_or('C');
    if letter == sys_letter.to_ascii_uppercase() {
        log.push(format!("目标就是系统盘 {letter}:，无需移动"));
        return Ok(());
    }

    let before = status_line();
    log.push(format!("原配置：{before}"));

    let mut entries: Vec<String> = Vec::new();
    let target = format!("{letter}:\\pagefile.sys {init_mb} {max_mb}");
    entries.push(target);
    if keep_small_dump {
        entries.push(format!("{sys_letter}:\\pagefile.sys 800 800"));
    }
    write_raw(&entries)?;
    log.push(format!("已写入：{}", entries.join("  |  ")));

    if init_mb > 0 {
        let need = init_mb as f64 / 1024.0;
        if let Some(info) = crate::win::volume_info(&root) {
            let free_gb = info.free_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
            if free_gb < need + 2.0 {
                log.push(format!(
                    "注意：{letter}: 剩余 {free_gb:.1} GB，页面文件要占 {need:.1} GB，空间偏紧"
                ));
            }
        }
        // 先预占空间，避免第一次用到时才分配失败
        let path = format!("{letter}:\\pagefile.sys");
        let p = std::path::Path::new(&path);
        if !p.exists() {
            match std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(p) {
                Ok(f) => {
                    if let Err(e) = f.set_len(init_mb * 1024 * 1024) {
                        log.push(format!("预占文件失败（不影响设置生效）：{e}"));
                    }
                }
                Err(e) => log.push(format!("预占文件失败（不影响设置生效）：{e}")),
            }
        }
    }

    log.push("设置已生效，重启后旧页面文件会自动删除、新页面文件开始使用".to_string());
    Ok(())
}

/// 按内存大小给默认值（MB）。
///
/// 直接复用 `lib.rs` 的 `pagefile_span`，保证三处口径完全一致
/// （在线瘦身 `tune()`、离线瘦身 `tune_offline()`、界面上这个默认值）：
/// * 初始 = 内存的一半，下限 512 MB
/// * 内存 <= 16 GB：最大 = 内存 x 1.5
/// * 内存 > 16 GB：最大 = 内存本身
/// * 读不到内存：按 4 GB 机器算，2048 ~ 6144
pub fn suggest_sizes() -> (u64, u64) {
    let ram = crate::win::total_ram_mb().unwrap_or(0);
    let (init, max) = crate::pagefile_span(ram);
    (u64::from(init), u64::from(max))
}

#[allow(dead_code)]
fn last_error() -> u32 {
    unsafe { GetLastError() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_show() {
        let e = parse_entry("D:\\pagefile.sys 8192 16384");
        assert_eq!(e.letter(), Some('D'));
        assert_eq!(e.init_mb, 8192);
        assert_eq!(e.max_mb, 16384);
        assert!(!e.is_system_managed());

        let m = parse_entry("C:\\pagefile.sys 0 0");
        assert!(m.is_system_managed());
        assert_eq!(m.letter(), Some('C'));
    }
}