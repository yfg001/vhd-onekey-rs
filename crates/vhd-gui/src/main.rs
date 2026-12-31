//! vhd1k-gui —— egui 版界面。
//!
//! 视觉参考 Windows 11 Fluent：左侧导航栏、卡片式内容区、圆角控件、
//! 强调色按钮、深色日志面板。所有耗时操作都丢到后台线程，界面不卡。
//!
//! 铁律：绘制函数里不许起进程。任何要访问系统状态的东西（注册表、diskpart）
//! 都只能在启动时或作业结束后算一次并缓存——否则一帧一次 reg.exe，软件光栅下会闪屏。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use eframe::egui;

use vhd_bcd as bcd;
use vhd_core as core;

/// 纯软件渲染（GDI）兜底：没有 D3D12/Vulkan/WARP 的 PE 里也能开界面。
mod filebrowse;
mod soft;

// ---------- 配色（Win11 亮色） ----------
const PAGE_BG: egui::Color32 = egui::Color32::from_rgb(0xF3, 0xF3, 0xF3);
const CARD_BG: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xFF, 0xFF);
const CONSOLE_BG: egui::Color32 = egui::Color32::from_rgb(0x1E, 0x1E, 0x1E);
const BORDER: egui::Color32 = egui::Color32::from_rgb(0xE5, 0xE5, 0xE5);
const TEXT: egui::Color32 = egui::Color32::from_rgb(0x1A, 0x1A, 0x1A);
const TEXT_WEAK: egui::Color32 = egui::Color32::from_rgb(0x6E, 0x6E, 0x6E);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x0F, 0x6C, 0xBD);
const ACCENT_DARK: egui::Color32 = egui::Color32::from_rgb(0x0B, 0x52, 0x93);
const ACCENT_SOFT: egui::Color32 = egui::Color32::from_rgb(0xE8, 0xF1, 0xFB);
const OK_GREEN: egui::Color32 = egui::Color32::from_rgb(0x0F, 0x7B, 0x0F);
const WARN_BG: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xF4, 0xCE);
const WARN_FG: egui::Color32 = egui::Color32::from_rgb(0x6B, 0x4A, 0x00);
/// 禁止类提示（会毁数据、不能做）用红底红字，和“注意一下”的黄条区分开
const BAD_BG: egui::Color32 = egui::Color32::from_rgb(0xFD, 0xE7, 0xE7);
const BAD_FG: egui::Color32 = egui::Color32::from_rgb(0xB4, 0x1E, 0x1E);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Create,
    Diff,
    Merge,
    Mount,
    Bcd,
    Repair,
}

enum Msg {
    Done(Result<String, String>),
    Note(String),
    /// BCD 条目读取完成（后台线程回传，避免界面卡在 bcdedit 上）
    BcdLoaded(Result<Vec<bcd::EntryDetail>, String>),
    /// 固件启动序列读取完成
    FwLoaded(Result<Vec<bcd::EntryDetail>, String>),
    /// NVRAM 里的固件启动项（Boot####）读取完成，附带 BootNext
    FwNvram(Vec<bcd::FwBootEntry>, Option<u16>),
    /// 引导环境扫描完成（Windows 安装 + ESP）
    RepairScanned(Box<bcd::ScanReport>),
    /// VHDX 扫描完成
    VhdxScanned(Vec<PathBuf>, Vec<Option<PathBuf>>),
    /// 安装源里的版本列表读取完成
    InstImages(Result<Vec<bcd::SourceImage>, String>),
    /// 引导修复后自动体检的结果
    HealthChecked(Vec<bcd::HealthItem>),
    /// 体检顺带查到的“启动管理器悬空引用”（`resumeobject` 指向不存在的对象）
    ResumeRef(Option<(String, Option<String>)>),
    /// 体检 / 修正加载器失败（后台线程回报）
    HealthFailed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BcdSub {
    Editor,
    Firmware,
    /// 体检：只读检查所有 VHD 启动项，问题列成清单，可一键改加载器路径
    Health,
}

struct App {
    tab: Tab,
    // 创建
    path: String,
    size_gb: u32,
    fixed: bool,
    prep: bool,
    letter: String,
    label: String,
    // 差分
    parent: String,
    child: String,
    // 合并
    merge_child: String,
    depth: u32,
    // 挂载
    mount_path: String,
    read_only: bool,
    /// 系统文件对话框打不开时用的内置浏览器（目标字段 + 浏览器状态）
    browser: Option<(PathWant, filebrowse::Browser)>,
    // BCD
    bcd_desc: String,
    bcd_efi: bool,
    /// 启动方式是否交给固件自动判定（默认是）。手动指定时才用 `bcd_efi`。
    bcd_efi_auto: bool,
    // —— 体检结果（只看不改，修由按钮触发）——
    health: Vec<bcd::HealthItem>,
    health_run: bool,
    /// 体检顺带查出的悬空 `resumeobject`：(悬空 GUID, 可指过去的恢复对象)
    health_resume: Option<(String, Option<String>)>,
    /// 体检 / 修正加载器正在后台跑
    health_loading: bool,
    // —— BCD 智能编辑 ——
    bcd_sub: BcdSub,
    bcd_store: Option<PathBuf>,
    /// PE 里探测到的全部离线 BCD 存储（多于一份时让用户挑，避免改到不在启动链上的那份）
    /// 「启动管理」页可选的离线 BCD 存储（按可信度排序：系统卷/系统盘所在磁盘在前，U 盘在后）
    bcd_stores: Vec<bcd::StoreCandidate>,
    /// 用户在存储选择器里手动指定的那一份
    bcd_store_pick: Option<PathBuf>,
    bcd_entries: Vec<bcd::EntryDetail>,
    /// 每个条目的系统盘实测版本（加载时算一次，绝不放进绘制流程）
    bcd_ver: Vec<(String, bcd::VersionProbe)>,
    /// 菜单显示顺序（只含加载器条目）
    bcd_order: Vec<String>,
    /// `displayorder` 里解析不到条目的元素个数。不为 0 时列表给它们留占位行，
    /// 并且禁止「上移/下移/保存顺序」——整表写回会把那条从菜单里抹掉（0.6.45 / 0.6.47）。
    bcd_menu_unresolved: usize,
    bcd_sel: Option<String>,
    bcd_loaded: bool,
    bcd_loading: bool,
    bcd_show_all: bool,
    /// 读取失败原因。存下来是为了**不再自动重试**——
    /// 否则非管理员下每帧都会起一次 bcdedit，日志瞬间刷到几百行。
    bcd_error: Option<String>,
    // 编辑缓冲
    e_desc: String,
    e_device: String,
    e_path: String,
    e_locale: String,
    e_testsigning: bool,
    e_nointegrity: bool,
    e_winpe: bool,
    e_detecthal: bool,
    e_safeboot: bool,
    // 全局设置缓冲
    g_timeout: u32,
    g_menu: bool,
    // 固化固件序列
    fw_entries: Vec<bcd::EntryDetail>,
    /// NVRAM 里的 Boot#### 解析结果，按分区 GUID 与上面的条目对应
    fw_nvram: Vec<bcd::FwBootEntry>,
    /// BootNext：一次性启动项
    fw_next: Option<u16>,
    fw_order: Vec<String>,
    fw_sel: Option<String>,
    fw_loaded: bool,
    /// 写操作完成后需要重新读一遍固件启动项（在 Msg::Done 里统一做，
    /// 避免先 load_fw() 把 busy 置真导致随后的 spawn() 被丢弃）
    reload_fw: bool,
    /// 写操作完成后需要重新读一遍 BCD 启动项。
    /// 起因：引导修复/添加启动项确实写进 BCD 了，但「启动管理」列表还是旧的，
    /// 用户看到的是“没加上”。现在凡是动过 BCD 的作业结束、以及切到「启动管理」页，
    /// 都会自动重新读一次。
    reload_bcd: bool,
    /// 本次会话能不能读固件 NVRAM（区分“没权限”和“真没有启动项”）
    nv_ok: bool,
    fw_loading: bool,
    // —— 引导修复 ——
    rep: Option<bcd::ScanReport>,
    rep_scanning: bool,
    rep_win: Option<char>,
    /// 选中的 ESP：`rep.esps` 下标（ESP 常常没有盘符，不能再存盘符）
    rep_esp: Option<usize>,
    rep_uefi: bool,
    /// BIOS 修复用的目标分区（系统分区/活动分区，按盘符存）
    rep_sys: Option<char>,
    /// 手输地址：填了就优先于上面的选择（枚举不到时的兜底）
    rep_sys_manual: String,
    /// BIOS 目标分区候选（带 bootmgr / \\Boot 的卷），扫描时刷一次
    rep_sys_parts: Vec<bcd::BootPart>,
    vhdx_files: Vec<PathBuf>,
    vhdx_pick: Vec<bool>,
    /// 与 `vhdx_files` 一一对应：这张盘是“已经差分子盘的父盘”时，带上它的子盘路径。
    /// 有值就不允许勾选、不允许加入启动菜单（启动进父盘会让子盘全部失效）。
    vhdx_child_of: Vec<Option<PathBuf>>,
    vhdx_scanning: bool,
    // —— 页面文件 ——
    pf_state: String,
    pf_target: String,
    pf_init: u64,
    pf_max: u64,
    pf_keep_dump: bool,
    /// 页面文件作业结束后刷新一次状态，避免在绘制里读注册表
    pf_pending: bool,
    // —— 一键装系统 ——
    /// 安装源：ISO 或 install.wim/esd 的路径
    inst_src: String,
    /// 读出来的可装版本
    inst_list: Vec<bcd::SourceImage>,
    /// 选中的版本索引
    inst_index: u32,
    /// 按 UEFI 写引导（默认跟随当前固件）
    inst_uefi: bool,
    /// 装完立即对离线系统做“防止占满”（关休眠/快速启动/系统还原，页面文件按内存 0.5～1.5 倍）
    inst_tune: bool,
    /// 0.6.35：Win7(6.1) 宿主引导兼容 —— 把 bootmgr/bootvhd.dll/字体/mui 从新装 VHDX 里补齐。
    /// 只在 WinPE 下有效（非 PE 时工具在 Win7 上根本起不来，且 System32 受 WFP 保护）。
    inst_win7fix: bool,
    /// 正在读版本列表（挂 ISO + dism 查询，要点时间）
    inst_loading: bool,
    /// 带引导文件的可移动介质（U 盘上那份 BCD 会把启动项带跑偏，装前先提示）
    inst_media: Vec<(char, String)>,
    // 运行态
    log: Vec<String>,
    log_open: bool,
    busy: bool,
    /// 缓存的“挂载是否撑满”状态。绝不能放在绘制函数里现查——
    /// 那是每帧一次 `reg query`（约60 进程/秒），界面会直接卡成闪屏。
    expand_state: Option<bool>,
    expand_pending: bool,
    is_admin: bool,
    /// 「关于」弹窗是否显示
    about_open: bool,
    /// 启动时的自完整性校验结果
    integrity: core::integrity::Integrity,
    /// 「装完系统瘦身」下方那句页面文件落位预告：(算出来的时刻, 文案)。
    /// 扫 A–Z 卷信息要走 26 次 Win32 调用，逐帧算太浪费，缓存 3 秒。
    pf_preview: Option<(std::time::Instant, String)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

/// bcdedit 的布尔元素取值是 yes/no，统一用这个避免 `if/else .to_string()` 的阅读歧义。
fn yn(v: bool) -> &'static str {
    if v { "yes" } else { "no" }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::new_with_ctx(&cc.egui_ctx)
    }

    /// 不经过 eframe 也能构造（软件渲染 / GDI 兜底时用）。
    fn new_with_ctx(ctx: &egui::Context) -> Self {
        install_cjk_font(ctx);
        install_style(ctx);
        let (tx, rx) = channel();
        let integrity = core::integrity::check();
        Self {
            tab: Tab::Create,
            path: String::from("D:\\vhd\\win11.vhdx"),
            size_gb: 40,
            fixed: false,
            prep: true,
            letter: String::from("W"),
            label: String::from("VHDSYS"),
            parent: String::new(),
            child: String::new(),
            merge_child: String::new(),
            depth: 1,
            mount_path: String::new(),
            read_only: false,
            browser: None,
            bcd_desc: String::new(),
            bcd_efi: false,
            bcd_efi_auto: true,
            health: Vec::new(),
            health_run: false,
            health_resume: None,
            health_loading: false,
            bcd_sub: BcdSub::Editor,
            bcd_store: None,
            bcd_stores: Vec::new(),
            bcd_store_pick: None,
            bcd_entries: Vec::new(),
            bcd_ver: Vec::new(),
            bcd_order: Vec::new(),
            bcd_menu_unresolved: 0,
            bcd_sel: None,
            bcd_loaded: false,
            bcd_loading: false,
            bcd_show_all: false,
            bcd_error: None,
            e_desc: String::new(),
            e_device: String::new(),
            e_path: String::new(),
            e_locale: String::new(),
            e_testsigning: false,
            e_nointegrity: false,
            e_winpe: false,
            e_detecthal: false,
            e_safeboot: false,
            g_timeout: 6,
            g_menu: true,
            fw_entries: Vec::new(),
            fw_nvram: Vec::new(),
            fw_next: None,
            fw_order: Vec::new(),
            fw_sel: None,
            fw_loaded: false,
            reload_fw: false,
            reload_bcd: false,
            nv_ok: false,
            fw_loading: false,
            rep: None,
            rep_scanning: false,
            rep_win: None,
            rep_esp: None,
            rep_uefi: core::win::is_uefi(),
            rep_sys: None,
            rep_sys_manual: String::new(),
            rep_sys_parts: Vec::new(),
            vhdx_files: Vec::new(),
            vhdx_pick: Vec::new(),
            vhdx_child_of: Vec::new(),
            vhdx_scanning: false,
            pf_state: core::pagefile::status_line(),
            pf_target: {
                // 默认放 D 盘；D 不存在就退回 E、F 之外的第一个非系统盘
                let sys = std::env::var("SystemDrive")
                    .ok()
                    .and_then(|s| s.chars().next())
                    .unwrap_or('C');
                let mut t = "D".to_string();
                if !std::path::Path::new("D:\\").exists() {
                    for c in ['D', 'E', 'G', 'H'] {
                        if c != sys && std::path::Path::new(&format!("{c}:\\")).exists() {
                            t = c.to_string();
                            break;
                        }
                    }
                }
                t
            },
            pf_init: core::pagefile::suggest_sizes().0,
            pf_max: core::pagefile::suggest_sizes().1,
            pf_keep_dump: false,
            pf_pending: false,
            inst_src: String::new(),
            inst_list: Vec::new(),
            inst_index: 0,
            inst_uefi: core::win::is_uefi(),
            inst_tune: true,
            inst_win7fix: true,
            inst_loading: false,
            inst_media: bcd::removable_boot_media(),
            log: {
                let mut v = vec![
                    "就绪。以管理员身份运行才能创建/挂载磁盘、修改 BCD。".to_string(),
                    "本工具只做磁盘与启动项操作，不动宿主机系统分区。".to_string(),
                    format!("受保护盘符（不建盘/不瘦身）：{:?}", core::protected_letters()),
                ];
                // R-10：混淆 KEY 与生成脚本不一致时，混淆串会变乱码
                if !core::obf::key_ok() {
                    v.push(
                        "[警告] 混淆数据与程序版本不匹配（KEY 标记校验失败），请使用官方发布包；\
                         继续操作可能出现路径/注册表操作异常"
                            .to_string(),
                    );
                }
                v
            },
            log_open: true,
            busy: false,
            expand_state: core::expand_on_mount(),
            expand_pending: false,
            is_admin: core::is_admin(),
            about_open: false,
            integrity,
            pf_preview: None,
            tx,
            rx,
        }
    }

    /// 内存里最多留这么多行日志：完整内容一直写在日志文件里，面板只留最近这段。
    /// 不设上限的话，PE 里 bcdedit/diskpart 输出一多，会话越跑越胖。
    const LOG_CAP: usize = 4000;

    /// 「装完系统瘦身」按钮下方那句落位预告：页面文件会写到哪个卷。
    ///
    /// 在线瘦身作用的是**当前运行系统**，系统盘取 `%SystemDrive%`；
    /// 扫 A–Z 卷信息是 26 次 Win32 调用，结果缓存 3 秒，不逐帧算。
    fn pf_preview_line(&mut self) -> String {
        const TTL: std::time::Duration = std::time::Duration::from_secs(3);
        if let Some((at, text)) = &self.pf_preview {
            if at.elapsed() < TTL {
                return text.clone();
            }
        }
        let sys = core::win::system_drive().unwrap_or('C');
        let need = core::pagefile_span(core::win::total_ram_mb().unwrap_or(0)).1;
        let mut candidates: Vec<(char, u64)> = Vec::new();
        for l in ('C'..='Z').collect::<Vec<_>>() {
            if let Some(v) = core::win::volume_info(&format!("{l}:\\")) {
                candidates.push((l, v.free_bytes));
            }
        }
        let text = match core::pick_pagefile_letter(
            sys,
            need,
            &candidates,
            &core::protected_letters(),
        ) {
            Some(l) => format!(
                "当前系统 {sys}:；页面文件将写到 {l}:（上限 {need} MB），系统卷不再放页面文件"
            ),
            None => format!(
                "当前系统 {sys}:；没有可用的非系统卷（或都放不下 {need} MB），\
                 页面文件只能留在系统卷——装了 VHD 的话动态盘会被它撑大"
            ),
        };
        self.pf_preview = Some((std::time::Instant::now(), text.clone()));
        text
    }

    fn note(&mut self, s: impl Into<String>) {
        let s = s.into();
        // 面板里出现的每一行都同步落盘。以前只写进内存，「打开日志」看到的是启动/字体/
        // 渲染后端那几行调试信息，真正的操作过程全在面板里、关掉界面就没了。
        // 报错由 log_line_ctx 顺手另存一份（带上下文），这里不用再判一次，否则会计两遍。
        crate::log_line_ctx(&s, Some(&self.log));
        if self.log.len() >= Self::LOG_CAP {
            // 一次多丢四分之一再补一行提示，免得之后每来一行都 remove(0) 搬一次内存
            let drop = Self::LOG_CAP / 4;
            self.log.drain(..drop);
            self.log.push(format!(
                "…（更早的 {drop} 行已从面板省略，完整内容见日志文件）"
            ));
        }
        self.log.push(s);
    }

    /// 这个作业会不会改 BCD 启动项。会改的话结束时自动重读列表——
    /// 以前只有固件启动序列会刷新，BCD 那份全靠用户自己点「重新读取」，
    /// 于是“引导修复明明加上了，启动管理里看不到”。
    fn touches_bcd(label: &str) -> bool {
        ["启动", "引导", "全局", "安装"]
            .iter()
            .any(|k| label.contains(k))
    }

    fn spawn<F>(&mut self, label: &str, job: F)
    where
        // 作业返回（内核日志, 结果）：内核日志是 diskpart/bcdedit 的原始输出，
        // 之前这些内容在 GUI 里被直接丢弃，用户只能看到“操作成功”，出了问题无从判断。
        F: FnOnce() -> (Vec<String>, Result<String, String>) + Send + 'static,
    {
        if self.busy {
            self.note(format!("[提示] 上一个操作还在进行，已忽略：{label}"));
            return;
        }
        self.busy = true;
        if Self::touches_bcd(label) {
            self.reload_bcd = true;
        }
        self.note(format!("[开始] {label}"));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (log, r) = job();
            for line in log {
                let t = line.trim();
                if !t.is_empty() {
                    let _ = tx.send(Msg::Note(t.to_string()));
                }
            }
            let _ = tx.send(Msg::Done(r));
        });
    }

    /// 和 `spawn` 一样，但把发送端交给作业，作业可以边跑边推日志（长操作的进度条）。
    fn spawn_tx<F>(&mut self, label: &str, job: F)
    where
        F: FnOnce(Sender<Msg>) -> (Vec<String>, Result<String, String>) + Send + 'static,
    {
        if self.busy {
            self.note(format!("[提示] 上一个操作还在进行，已忽略：{label}"));
            return;
        }
        self.busy = true;
        if Self::touches_bcd(label) {
            self.reload_bcd = true;
        }
        self.note(format!("[开始] {label}"));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let live = tx.clone();
            let (log, r) = job(live);
            for line in log {
                let t = line.trim();
                if !t.is_empty() {
                    let _ = tx.send(Msg::Note(t.to_string()));
                }
            }
            let _ = tx.send(Msg::Done(r));
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Done(r) => {
                    self.busy = false;
                    match r {
                        Ok(s) => {
                            if s.trim().is_empty() {
                                self.note("[完成] 操作成功");
                            } else {
                                self.note(format!("[完成] {s}"));
                            }
                        }
                        Err(e) => self.note(format!("[失败] {e}")),
                    }
                    // 写操作完成后才重新读取：不能先 load_fw() 再 spawn()，
                    // 因为 load_fw() 会把 busy 置真，spawn() 见到 busy 会直接丢弃作业，
                    // 表现就是“点了上移没任何反应”。
                    if self.reload_fw {
                        self.reload_fw = false;
                        self.fw_loaded = false;
                        self.load_fw();
                    }
                }
                Msg::Note(s) => self.note(s),
                Msg::BcdLoaded(r) => {
                    self.bcd_loading = false;
                    self.busy = false;
                    match r {
                        Ok(v) => {
                            self.adopt_bcd(v);
                            self.bcd_loaded = true;
                        }
                        Err(e) => {
                            self.note(format!("[失败] 读取 BCD：{e}"));
                            self.bcd_error = Some(e);
                            self.bcd_loaded = true;
                        }
                    }
                }
                Msg::FwLoaded(r) => {
                    self.fw_loading = false;
                    self.busy = false;
                    match r {
                        Ok(v) => {
                            self.adopt_firmware(v);
                            self.fw_loaded = true;
                        }
                        Err(e) => {
                            // 很多机器上 `bcdedit /enum firmware` 直接报“无法打开启动配置数据存储”，
                            // 这不影响使用：启动项以 NVRAM 直读为准。
                            if e.contains("无法打开启动配置数据存储") || e.contains("系统找不到指定的文件") {
                                self.note(format!(
                                    "[提示] bcdedit 打不开存储（{e}），启动项改为直读 NVRAM"
                                ));
                            } else {
                                self.note(format!("[失败] 读取固件启动序列：{e}"));
                            }
                        }
                    }
                }
                Msg::FwNvram(v, next) => {
                    if v.is_empty() {
                        let ok = bcd::nvram_readable();
                        self.nv_ok = ok;
                        if ok {
                            self.note("[提示] 固件 NVRAM 里没有启动项（BootOrder 为空）".to_string());
                        } else {
                            self.note("[提示] 读不到固件 NVRAM：需要以管理员身份运行（SeSystemEnvironmentPrivilege）".to_string());
                        }
                    } else {
                        self.nv_ok = true;
                        self.note(format!("[完成] 直读 NVRAM：{} 个固件启动项", v.len()));
                    }
                    self.fw_nvram = v;
                    self.fw_next = next;
                    // 选中项跟着数据源走
                    let keep = self.fw_sel.clone().filter(|k| {
                        k.starts_with("nv:")
                            && self
                                .fw_nvram
                                .iter()
                                .any(|n| format!("nv:{:04X}", n.index) == *k)
                    });
                    self.fw_sel = keep.or_else(|| {
                        self.fw_nvram
                            .first()
                            .map(|n| format!("nv:{:04X}", n.index))
                    });
                }
                Msg::HealthChecked(items) => {
                    self.health_loading = false;
                    let n = items.len();
                    self.health = items;
                    self.health_run = true;
                    if n == 0 {
                        self.note("[体检] 通过：VHD 启动项的设备指向、加载器、差分链都没问题");
                    } else {
                        self.note(format!(
                            "[体检] 发现 {n} 条启动项有问题，见「体检」结果卡（可一键修正加载器路径）"
                        ));
                        self.tab = Tab::Bcd;
                        self.bcd_sub = BcdSub::Health;
                    }
                }
                Msg::ResumeRef(r) => {
                    if let Some((dead, _)) = &r {
                        let short = dead
                            .trim_start_matches('{')
                            .split('-')
                            .next()
                            .unwrap_or(dead)
                            .to_string();
                        self.note(format!(
                            "[体检] 启动管理器的 resumeobject 指向 {short}，但 BCD 里没有这个对象（悬空引用，\
                             不影响开机，也不影响休眠恢复；可在「体检」卡里一键指回真实恢复对象）"
                        ));
                    }
                    self.health_resume = r;
                }
                Msg::HealthFailed(e) => {
                    self.health_loading = false;
                    self.health_run = false;
                    self.note(format!("[体检失败] {e}（BCD 读写需要管理员权限）"));
                }
                Msg::RepairScanned(r) => {
                    self.rep_scanning = false;
                    self.busy = false;
                    let win = r.windows.iter().map(|w| w.letter).collect::<Vec<_>>();
                    self.rep_uefi = r.uefi || self.rep_uefi;
                    let esp_note = r
                        .esps
                        .iter()
                        .map(|e| e.label())
                        .collect::<Vec<_>>()
                        .join("、");
                    self.note(format!(
                        "[完成] 扫描到 {} 套 Windows、{} 个 ESP（固件：{}）{}",
                        r.windows.len(),
                        r.esps.len(),
                        if r.uefi { "UEFI" } else { "BIOS" },
                        if esp_note.is_empty() {
                            String::new()
                        } else {
                            format!("，ESP：{esp_note}")
                        }
                    ));
                    if !self.rep_win.is_some_and(|c| win.contains(&c)) {
                        self.rep_win = win.first().copied();
                    }
                    self.rep_esp = if r.esps.is_empty() { None } else { Some(0) };
                    self.rep_sys_parts = bcd::boot_partitions();
                    if !self.rep_sys.is_some_and(|c| self.rep_sys_parts.iter().any(|p| p.letter == c)) {
                        self.rep_sys = self.rep_sys_parts.first().map(|p| p.letter);
                    }
                    self.rep = Some(*r);
                }
                Msg::VhdxScanned(v, child_of) => {
                    self.vhdx_scanning = false;
                    self.busy = false;
                    // 父盘（已经差分成子盘的）默认不勾、也不允许勾：启动进父盘会写坏所有子盘
                    self.vhdx_child_of = child_of;
                    self.vhdx_pick = self.vhdx_child_of.iter().map(|c| c.is_none()).collect();
                    let blocked = self.vhdx_child_of.iter().filter(|c| c.is_some()).count();
                    self.note(format!(
                        "[完成] 扫描到 {} 个虚拟磁盘{}",
                        v.len(),
                        if blocked > 0 {
                            format!("，其中 {blocked} 个是父盘（已差分子盘，默认不加入）")
                        } else {
                            String::new()
                        }
                    ));
                    self.vhdx_files = v;
                }
                Msg::InstImages(r) => {
                    self.inst_loading = false;
                    self.busy = false;
                    match r {
                        Ok(v) => {
                            self.note(format!("[完成] 安装源里有 {} 个可装版本", v.len()));
                            if !v.iter().any(|i| i.index == self.inst_index) {
                                self.inst_index = v.first().map_or(0, |i| i.index);
                            }
                            self.inst_list = v;
                        }
                        Err(e) => {
                            self.inst_list.clear();
                            self.note(format!("[失败] {e}"));
                        }
                    }
                }
            }
        }
        // 动过 BCD 的作业结束之后再重读列表（顺序很重要：先读完消息再刷新，
        // 否则 load_bcd 把 busy 置真，后面的作业会被 spawn 丢掉）
        if self.reload_bcd && !self.busy {
            self.reload_bcd = false;
            self.bcd_loaded = false;
            self.load_bcd();
        }
        if self.busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        } else if self.pf_pending {
            // 作业结束后只读一次注册表
            self.pf_state = core::pagefile::status_line();
            self.pf_pending = false;
        } else if self.expand_pending {
            // 只在作业结束后刷新一次缓存状态，绝不放进绘制流程
            self.expand_state = core::expand_on_mount();
            self.expand_pending = false;
            ctx.request_repaint();
        }
    }

    // ---------------- 各页内容 ----------------

    fn ui_create(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "磁盘镜像");
            field(ui, "文件位置", "目标分区必须是 NTFS，容量要放得下设定值");
            if path_row(ui, &mut self.path) {
                match pick_new("win11.vhdx") {
                    Pick::Got(p) => self.path = p,
                    Pick::Cancelled => {}
                    Pick::Unavailable => self.open_browser(PathWant::Create),
                }
            }
            ui.add_space(14.0);

            ui.columns(2, |cols| {
                cols[0].label(field_text("容量"));
                cols[0].horizontal(|ui| {
                    ui.add_sized(
                        [96.0, 32.0],
                        egui::DragValue::new(&mut self.size_gb)
                            .range(1..=2048)
                            .suffix(" GB")
                            .speed(1.0),
                    );
                    ui.add_space(6.0);
                    switch_row(ui, &mut self.fixed, "固定大小");
                });
                cols[1].label(field_text("盘符与卷标"));
                cols[1].horizontal(|ui| {
                    ui.add_sized(
                        [56.0, 32.0],
                        egui::TextEdit::singleline(&mut self.letter)
                            .margin(egui::Margin::symmetric(8, 6)),
                    );
                    ui.add_space(6.0);
                    ui.add_sized(
                        [ui.available_width().max(90.0), 32.0],
                        egui::TextEdit::singleline(&mut self.label)
                            .margin(egui::Margin::symmetric(8, 6)),
                    );
                });
            });

            ui.add_space(14.0);
            switch_row(ui, &mut self.prep, "创建后建分区并格式化为 NTFS");

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if primary(ui, !self.busy, "创建磁盘").clicked() {
                    let mut d = core::NewDisk::new(
                        PathBuf::from(self.path.trim()),
                        self.size_gb as u64 * 1024,
                    );
                    d.expandable = !self.fixed;
                    d.prep_partition = self.prep;
                    d.letter = self.letter.trim().chars().next();
                    d.label = self.label.clone();
                    self.spawn("创建并格式化", move || {
                        let mut log = Vec::new();
                        let r = core::create_disk(&d, &mut log)
                            .map(|_| String::new())
                            .map_err(|e| e.to_string());
                        (log, r)
                    });
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });

        ui.add_space(12.0);
        hint(ui, "动态扩展盘只占实际使用空间，但要求分区剩余空间大于设定容量；固定盘一次性占满，读写更稳定。");

        // —— 一键装系统 ——
        ui.add_space(14.0);
        card(ui, |ui| {
            card_title(ui, "一键安装 Windows 到该磁盘");
            field(
                ui,
                "安装源",
                "选 ISO 或已解压的 install.wim / install.esd（映像必须是微软原版，不支持 Ghost/GHO）",
            );
            ui.horizontal(|ui| {
                ui.add_sized(
                    [(ui.available_width() - 96.0).max(140.0), 32.0],
                    egui::TextEdit::singleline(&mut self.inst_src)
                        .hint_text("X:\\Win11.iso")
                        .margin(egui::Margin::symmetric(8, 6)),
                );
                ui.add_space(6.0);
                if secondary(ui, "浏览").clicked() {
                    match pick_install_source() {
                        Pick::Got(p) => {
                            self.inst_src = p;
                            self.inst_list.clear();
                            self.inst_index = 0;
                        }
                        Pick::Cancelled => {}
                        Pick::Unavailable => self.open_browser(PathWant::InstSrc),
                    }
                }
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if secondary(ui, "读取版本").clicked() {
                    self.load_inst_images();
                }
                ui.add_space(6.0);
                if self.inst_loading {
                    ui.spinner();
                    ui.label(
                        egui::RichText::new("正在挂载安装源并读取版本…")
                            .size(12.0)
                            .color(TEXT_WEAK),
                    );
                } else if !self.inst_list.is_empty() {
                    let cur = self
                        .inst_list
                        .iter()
                        .find(|i| i.index == self.inst_index).map_or_else(|| "选择版本".to_string(), |i| format!("{}  {}", i.index, i.name));
                    egui::ComboBox::from_id_salt("inst_ver")
                        .selected_text(cur)
                        .width(300.0)
                        .show_ui(ui, |ui| {
                            for img in &self.inst_list {
                                ui.selectable_value(
                                    &mut self.inst_index,
                                    img.index,
                                    format!("{}  {}", img.index, img.name),
                                );
                            }
                        });
                }
            });

            ui.add_space(12.0);
            let fw_mode = if core::win::is_uefi() { "UEFI" } else { "BIOS" };
            let fw_label = format!("按 UEFI 写引导（当前固件：{fw_mode}）");
            switch_row(ui, &mut self.inst_uefi, &fw_label);
            switch_row(
                ui,
                &mut self.inst_tune,
                "装完自动瘦身（禁止挂载撑满 + 关休眠/快速启动/系统还原，页面文件按内存 0.5～1.5 倍）",
            );
            // 0.6.35：Win7 宿主引导兼容（只在 PE 下可用）
            if core::win::is_pe() {
                switch_row(
                    ui,
                    &mut self.inst_win7fix,
                    "Win7 宿主引导兼容（宿主是 Win7 时，从新装系统补齐 bootmgr/bootvhd.dll/字体，修复“菜单里看不到 VHDX”“菜单英文/中文变问号”）",
                );
                hint(
                    ui,
                    "判定依据：先看活动分区 \\bootmgr 是否已被 bcdboot 换成新系统那一份（是就不用补齐）；\
                     否则读版本，6.1 才补齐。读不到版本且文件也不一致时不改动任何文件，日志会提示核对。",
                );
            } else {
                self.inst_win7fix = false;
                hint(
                    ui,
                    "Win7 宿主引导兼容：仅 WinPE 下可用（当前不是 PE 环境，已跳过；Win7 系统里工具本身也起不来）。",
                );
            }
            ui.add_space(14.0);

            let can_go = !self.inst_list.is_empty() && !self.busy;
            ui.horizontal(|ui| {
                if primary(ui, can_go, "开始安装").clicked() {
                    let vhd = PathBuf::from(self.path.trim());
                    let letter = self.letter.trim().chars().next();
                    let src = PathBuf::from(self.inst_src.trim());
                    match (letter, vhd.is_file(), src.exists()) {
                        (None, _, _) => self.note("[提示] 请先填一个盘符，装完要用它挂载"),
                        (_, false, _) => self.note(format!(
                            "[提示] {} 不存在，先在上面创建磁盘",
                            vhd.display()
                        )),
                        (_, _, false) => self.note("[提示] 安装源不存在"),
                        (Some(l), true, true) => {
                            let mut opt = bcd::InstallOptions::new(&vhd, l, &src);
                            opt.index = self.inst_index;
                            opt.uefi = self.inst_uefi;
                            opt.tune = self.inst_tune;
                            opt.win7_compat = self.inst_win7fix;
                            self.spawn_tx("一键安装 Windows 到 VHD", move |tx| {
                                let mut log = Vec::new();
                                let mut progress = |s: String| {
                                    let _ = tx.send(Msg::Note(s));
                                };
                                let r = bcd::install(&opt, &mut log, &mut progress)
                                    .map_err(|e| e.to_string());
                                (log, r)
                            });
                        }
                    }
                }
                if self.busy {
                    ui.spinner();
                }
            });

            // 2026-12-17 现场：文件位置填了 12 GB 的 vhdx，盘符那格还留着上次的 W:（10 GB 那个盘），
            // 结果一直往 10 GB 里装、只报一句“空间不足”。装之前把「装哪个文件、落到哪个盘符、卷多大」
            // 摊在这块空当里，盘符挂错一眼就能看出来。
            ui.add_space(10.0);
            install_target_block(ui, &self.path, &self.letter);

            // 0.6.29：U 盘/移动硬盘上那份 BCD 会把启动项带跑偏（旧电脑 OOBE 崩在
            // specialize：BCD: File is not system store）。装之前就摆在这儿，别等事后猜日志。
            if !self.inst_media.is_empty() {
                let list = self
                    .inst_media
                    .iter()
                    .map(|(c, what)| format!("{c}:（{what}）"))
                    .collect::<Vec<_>>()
                    .join("、");
                ui.add_space(10.0);
                banner(
                    ui,
                    &format!(
                        "检测到可移动介质上也有引导文件：{list}。固件可能先看到它，启动项就会写进 U 盘那份 BCD，\
                         进系统时报「BCD: File is not system store」。装之前建议先拔掉 U 盘 / 移动硬盘。"
                    ),
                    egui::Color32::from_rgb(0xFF, 0xF4, 0xE5),
                    egui::Color32::from_rgb(0x8A, 0x4B, 0x08),
                );
            }

            ui.add_space(8.0);
            hint(
                ui,
                "流程：挂载安装源 -> dism 应用映像到 VHD -> bcdboot 写引导 -> 启动项指向 VHD 文件。\
                 应用映像通常 20~40 分钟，期间请不要关窗口；日志会按 10% 报进度。",
            );
        });

        ui.add_space(12.0);
        hint(
            ui,
            "装完重启即可在启动菜单里看到新条目；首次进入会展开系统文件，VHD 会明显变大，属正常现象。",
        );
    }

    /// 读安装源里的版本列表：要挂 ISO 再跑 dism，放后台线程，
/// 中间状态用 Msg::Note 实时推到日志，界面不会假死。
    fn load_inst_images(&mut self) {
        let src = PathBuf::from(self.inst_src.trim());
        if src.as_os_str().is_empty() {
            self.note("[提示] 先选安装源（ISO 或 install.wim / install.esd）");
            return;
        }
        if !src.exists() {
            self.note(format!("[提示] 找不到 {}", src.display()));
            return;
        }
        if self.inst_loading || self.busy {
            return;
        }
        self.inst_loading = true;
        self.busy = true;
        // 顺手重扫一次可移动介质：插拔 U 盘后才点「读取版本」也能马上看到提示
        self.inst_media = bcd::removable_boot_media();
        self.note("[开始] 读取安装源版本");
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let live = tx.clone();
            let r = (|| -> Result<Vec<bcd::SourceImage>, String> {
                let mut root = src.clone();
                let mut guard: Option<bcd::install::IsoMount> = None;
                if src.is_file() && bcd::install::find_image_file(&src).is_none() {
                    let g = bcd::install::mount_iso_guard(&src).map_err(|e| e.to_string())?;
                    let _ = live.send(Msg::Note(format!("[信息] 已挂载 ISO -> {}:", g.letter)));
                    root = PathBuf::from(format!("{}:\\", g.letter));
                    guard = Some(g);
                }
                let out = (|| {
                    let wim = bcd::install::find_image_file(&root).ok_or_else(|| {
                        format!(
                            "安装源里找不到装镜像：{}（认 sources\\install.wim|esd，也认目录里唯一的 *.wim/*.esd/*.swm）",
                            src.display()
                        )
                    })?;
                    bcd::install::wim_info(&wim).map_err(|e| e.to_string())
                })();
                // guard drop -> ISO 卸载（成功/失败都卸）
                drop(guard);
                out
            })();
            let _ = tx.send(Msg::InstImages(r));
        });
    }

    fn ui_diff(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "差分磁盘");
            hint(
                ui,
                "前提：父盘里的系统必须已经完成第一次启动（OOBE 到桌面）并干净关机，\
                 再做差分；从刚装完、还没进过系统的父盘派生，子盘启动会黑屏。\
                 父盘路径之后不能改名或移动。\
                 创建完成后会自动给子盘建启动项、并删掉指向父盘的那条（父盘原是默认项就把子盘设为默认）\
                 —— 别在创建完立刻重启进父盘。",
            );
            ui.add_space(8.0);
            field(ui, "父盘位置", "差分盘只读取父盘，写入全部落在子盘");
            if path_row(ui, &mut self.parent) {
                match pick_existing() {
                    Pick::Got(p) => self.parent = p,
                    Pick::Cancelled => {}
                    Pick::Unavailable => self.open_browser(PathWant::DiffParent),
                }
            }
            ui.add_space(12.0);

            field(ui, "子盘位置", "VHD 需与父盘同目录（VHDX 无此限制），文件名自定");
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 108.0).max(160.0);
                ui.add_sized(
                    [w, 32.0],
                    egui::TextEdit::singleline(&mut self.child)
                        .margin(egui::Margin::symmetric(8, 6)),
                );
                if secondary_sized(ui, "自动命名", egui::vec2(96.0, 32.0)).clicked() {
                    let p = PathBuf::from(self.parent.trim());
                    if p.exists() {
                        self.child = core::suggest_child_name(&p).display().to_string();
                    }
                }
            });

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if primary(ui, !self.busy, "创建差分磁盘").clicked() {
                    let parent = PathBuf::from(self.parent.trim());
                    let child = PathBuf::from(self.child.trim());
                    // R-01：这一步会**删掉父盘启动项**再建子盘条目，属于破坏性动作，先确认
                    if !ask_yes_no(
                        "创建差分磁盘前置操作",
                        "创建差分完成后，会把启动菜单里指向「父盘」的那条启动项删除，\
                         并新建一条指向子盘的条目。\n\n\
                         如果删除或新建失败，重启进父盘会让这张子盘立刻失效。\n确定继续？",
                    ) {
                        self.note("[取消] 用户取消了创建差分（未改动引导）");
                        return;
                    }
                    self.spawn("创建差分", move || {
                        let mut log = Vec::new();
                        // 建完立刻把引导改到子盘：不这么做的话，用户忘了加子盘启动项就重启，
                        // 菜单还指着父盘，一进父盘写一次所有子盘当场全废（2026-12-17 提出的风险）。
                        let r = match core::create_diff(&parent, &child, None, &mut log) {
                            Ok(_) => match bcd::adopt_child_entry(&parent, &child, None, &mut log) {
                                Ok(id) => Ok(format!("差分盘已创建，启动项已改到子盘 {id}")),
                                Err(e) => {
                                    log.push(format!(
                                        "[警告] 差分盘已创建，但启动项没能改到子盘：{e}"
                                    ));
                                    log.push(
                                        "在启动菜单里把这条子盘加进去之前，千万不要重启进父盘：\
                                         一进父盘写入一次，这张子盘（以及它下面所有子盘）立刻全部失效。"
                                            .to_string(),
                                    );
                                    Ok(format!("差分盘已创建，但启动项未改动（{e}）"))
                                }
                            },
                            Err(e) => Err(e.to_string()),
                        };
                        (log, r)
                    });
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });

        ui.add_space(12.0);
        hint(ui, "删除子盘即“秒还原”——测试软件、试装更新时最有用的一招。");
    }

    fn ui_merge(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "合并到父盘");
            field(ui, "待合并的子盘", "合并会把子盘的写入真正落回父盘");
            if path_row(ui, &mut self.merge_child) {
                match pick_existing() {
                    Pick::Got(p) => self.merge_child = p,
                    Pick::Cancelled => {}
                    Pick::Unavailable => self.open_browser(PathWant::MergeChild),
                }
            }
            ui.add_space(12.0);
            field(ui, "合并层数", "多层差分链时填写深度，单层填 1");
            ui.add_sized(
                [96.0, 32.0],
                egui::DragValue::new(&mut self.depth).range(1..=64).speed(1.0),
            );

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if primary(ui, !self.busy, "开始合并").clicked() {
                    let child = PathBuf::from(self.merge_child.trim());
                    let depth = self.depth;
                    self.spawn("合并", move || {
                        let mut log = Vec::new();
                        let r = core::merge(&child, depth, &mut log)
                            .map(|_| String::new())
                            .map_err(|e| e.to_string());
                        (log, r)
                    });
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });

        ui.add_space(12.0);
        banner(
            ui,
            "合并不可逆。建议先导出 BCD 备份并复制一份父盘文件，再动手。",
            WARN_BG,
            WARN_FG,
        );
    }

    fn ui_mount(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_title(ui, "挂载 / 分离");
            field(ui, "虚拟磁盘位置", "挂载后可像普通磁盘一样分区、拷文件");
            if path_row(ui, &mut self.mount_path) {
                match pick_existing() {
                    Pick::Got(p) => self.mount_path = p,
                    Pick::Cancelled => {}
                    Pick::Unavailable => self.open_browser(PathWant::Mount),
                }
            }
            ui.add_space(12.0);
            switch_row(ui, &mut self.read_only, "只读挂载");

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if primary(ui, !self.busy, "挂载").clicked() {
                    let p = PathBuf::from(self.mount_path.trim());
                    let ro = self.read_only;
                    self.spawn("挂载", move || {
                        let mut log = Vec::new();
                        let r = core::attach(&p, ro, None, &mut log)
                            .map(|_| String::new())
                            .map_err(|e| e.to_string());
                        (log, r)
                    });
                }
                if secondary(ui, "分离").clicked() {
                    let p = PathBuf::from(self.mount_path.trim());
                    self.spawn("分离", move || {
                        let mut log = Vec::new();
                        let r = core::detach(&p, &mut log)
                            .map(|_| String::new())
                            .map_err(|e| e.to_string());
                        (log, r)
                    });
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });

        ui.add_space(12.0);
        card(ui, |ui| {
            card_title(ui, "空间管理");
            ui.label(
                egui::RichText::new("压缩前请先分离该盘；瘦身要在“正在运行的那套系统”里点，改的是当前系统。")
                    .size(12.5)
                    .color(TEXT_WEAK),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if secondary(ui, "压缩空间")
                    .on_hover_text("收回动态盘里已删除但仍占用的块；先对系统盘 ReTrim 效果更好")
                    .clicked()
                {
                    let p = PathBuf::from(self.mount_path.trim());
                    self.spawn("压缩空间", move || {
                        let mut log = Vec::new();
                        let r = match core::compact(&p, &mut log) {
                            Ok((before, after)) => {
                                let mb = |b: u64| b as f64 / 1024.0 / 1024.0;
                                Ok(if after < before {
                                    format!(
                                        "{:.1} MB -> {:.1} MB，回收 {:.1} MB",
                                        mb(before),
                                        mb(after),
                                        mb(before - after)
                                    )
                                } else {
                                    format!("{:.1} MB，没有可回收的空间", mb(before))
                                })
                            }
                            Err(e) => Err(e.to_string()),
                        };
                        (log, r)
                    });
                }
                if secondary(ui, "装完系统瘦身")
                    .on_hover_text("关休眠/快速启动、关系统还原、关预留存储、页面文件按内存 0.5～1.5 倍（优先放到非系统盘）")
                    .clicked()
                {
                    // 在线瘦身作用的是**当前运行系统**，系统盘取 %SystemDrive%，
                    // 不能用建盘页面的盘符（0.6.53 修：那是 VHD 自己的卷，不是系统盘）。
                    let sys_letter = core::win::system_drive().unwrap_or('C');
                    self.spawn("瘦身", move || {
                        let mut log = Vec::new();
                        let r = match core::tune(sys_letter, &mut log) {
                            Ok(report) => Ok(format!(
                                "已对 {sys_letter}: 应用瘦身设置；页面文件 → {pf_letter}:（{pf_min}～{pf_max} MB，重启后生效）",
                                pf_letter = report.pf_letter,
                                pf_min = report.pf_min,
                                pf_max = report.pf_max,
                            )),
                            Err(e) => Err(e.to_string()),
                        };
                        (log, r)
                    });
                }

                // 页面文件落位预告：点击前就能看到会写到哪个卷。
                // 扫 A–Z 的卷信息有开销（26 次 Win32 调用），走 3 秒缓存，不逐帧扫。
                let pf_line = self.pf_preview_line();
                ui.add_space(6.0);
                hint(ui, &pf_line);
            });
        });

        ui.add_space(12.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("挂载展开策略").size(15.0).strong().color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match self.expand_state {
                        Some(true) => badge(ui, "会撑满", WARN_FG, WARN_BG),
                        Some(false) => badge(ui, "不撑满", OK_GREEN, egui::Color32::from_rgb(0xE6, 0xF4, 0xEA)),
                        None => badge(ui, "系统默认", TEXT_WEAK, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0)),
                    }
                });
            });
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("VirtualDiskExpandOnMount。设为 4（不展开）时动态盘只在真实写入时增长，不会一挂载就吃到最大容量。")
                    .size(12.5)
                    .color(TEXT_WEAK),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if secondary(ui, "禁止撑满（推荐）").clicked() {
                    self.spawn("设置挂载展开策略", move || {
                        let mut log = Vec::new();
                        let r = core::set_expand_on_mount(false, &mut log)
                            .map(|_| "已禁止挂载时撑满动态盘".to_string())
                            .map_err(|e| e.to_string());
                        (log, r)
                    });
                    self.expand_pending = true;
                }
                if secondary(ui, "恢复旧行为").clicked() {
                    self.spawn("恢复挂载展开", move || {
                        let mut log = Vec::new();
                        let r = core::set_expand_on_mount(true, &mut log)
                            .map(|_| "已恢复：挂载时撑满动态盘".to_string())
                            .map_err(|e| e.to_string());
                        (log, r)
                    });
                    self.expand_pending = true;
                }
            });
        });

        ui.add_space(12.0);
        card(ui, |ui| {
            card_title(ui, "页面文件（pagefile.sys）");
            hint(
                ui,
                "动态虚拟盘膨胀的最大来源就是页面文件。把它挪到数据盘（默认 D:），系统盘写入立刻少一大截，差分盘才压得下去。",
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("当前").size(12.5).color(TEXT_WEAK));
                ui.label(
                    egui::RichText::new(&self.pf_state)
                        .size(12.5)
                        .color(TEXT)
                        .strong(),
                );
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.label(field_text("放到"));
                ui.add_sized(
                    [46.0, 32.0],
                    egui::TextEdit::singleline(&mut self.pf_target).char_limit(1),
                );
                ui.label(egui::RichText::new(":").size(13.0).color(TEXT_WEAK));
                ui.add_space(14.0);
                ui.label(field_text("初始"));
                ui.add_sized(
                    [92.0, 32.0],
                    egui::DragValue::new(&mut self.pf_init)
                        .range(256..=262144)
                        .suffix(" MB")
                        .speed(64.0),
                );
                ui.add_space(8.0);
                ui.label(field_text("最大"));
                ui.add_sized(
                    [92.0, 32.0],
                    egui::DragValue::new(&mut self.pf_max)
                        .range(256..=262144)
                        .suffix(" MB")
                        .speed(64.0),
                );
            });
            ui.add_space(10.0);
            switch_row(
                ui,
                &mut self.pf_keep_dump,
                "系统盘另留 800MB 小页面文件（要保留内核崩溃转储才勾）",
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let letter = self.pf_target.trim().chars().next().unwrap_or('D');
                if primary(ui, !self.busy, "移动到该盘").clicked() {
                    let init = self.pf_init;
                    let max = self.pf_max.max(self.pf_init);
                    let keep = self.pf_keep_dump;
                    self.spawn("设置页面文件", move || {
                        let mut log = Vec::new();
                        let r = core::pagefile::move_to(letter, init, max, keep, &mut log)
                            .map(|_| "重启后生效".to_string());
                        (log, r)
                    });
                    self.pf_pending = true;
                }
                if secondary(ui, "刷新").clicked() {
                    self.pf_state = core::pagefile::status_line();
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });
    }

// ---------------- 引导修复 ----------------

    fn load_repair(&mut self) {
        if self.rep_scanning {
            return;
        }
        self.rep_scanning = true;
        self.busy = true;
        self.note("[开始] 扫描引导环境");
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = bcd::scan();
            let _ = tx.send(Msg::RepairScanned(Box::new(r)));
        });
    }

    fn load_vhdx(&mut self) {
        if self.vhdx_scanning {
            return;
        }
        self.vhdx_scanning = true;
        self.busy = true;
        self.note("[开始] 扫描 VHDX");
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let v = bcd::scan_vhdx(&[]);
            // 父盘判定要读每个盘的头部（VHDX 还得跳去 192 KiB 读元数据表），
            // 必须在后台线程算完再送回界面 —— 放主线程处理 Msg 时算，盘一多（或 PE 里
            // 慢速盘）就是几十上百毫秒的定格，正是“界面卡一下”的来源。
            let parents = bcd::parents_with_children(&v);
            let child_of: Vec<Option<PathBuf>> = v
                .iter()
                .map(|p| bcd::parent_lookup(&parents, p))
                .collect();
            let _ = tx.send(Msg::VhdxScanned(v, child_of));
        });
    }

    fn ui_repair(&mut self, ui: &mut egui::Ui) {
        if self.rep.is_none() && !self.rep_scanning {
            self.load_repair();
        }

        // —— 环境 ——
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("引导环境").size(15.0).strong().color(TEXT));
                if let Some(r) = &self.rep {
                    badge(
                        ui,
                        if r.uefi { "UEFI" } else { "BIOS/Legacy" },
                        TEXT_WEAK,
                        egui::Color32::from_rgb(0xF0, 0xF0, 0xF0),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if secondary(ui, "重新扫描").clicked() {
                        self.rep = None;
                        self.load_repair();
                    }
                });
            });
            ui.add_space(10.0);

            let Some(rep) = self.rep.clone() else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(egui::RichText::new("正在扫描 Windows 安装与 ESP…").size(12.5).color(TEXT_WEAK));
                });
                return;
            };

            if rep.windows.is_empty() {
                banner(
                    ui,
                    "没有找到任何 Windows 安装。请在能读到系统盘的 Windows 或 PE 里运行。\
                     装在 VHD 里的系统要先在「挂载与空间」里挂上盘符（含 \\Windows\\System32\\ntoskrnl.exe）\
                     才会出现在这里。",
                    WARN_BG,
                    WARN_FG,
                );
            } else {
                ui.label(field_text("检测到的系统（点击选择要修复的对象）"));
                ui.add_space(6.0);
                for w in &rep.windows {
                    let sel = self.rep_win == Some(w.letter);
                    let modes = match (w.efi, w.bios) {
                        (true, true) => "UEFI / BIOS",
                        (true, false) => "UEFI",
                        (false, true) => "BIOS",
                        (false, false) => "",
                    };
                    let text = format!(
                        "{}:   {}   {}   {}",
                        w.letter,
                        w.family(),
                        if w.version.is_empty() { "版本未知" } else { w.version.as_str() },
                        modes
                    );
                    if ui.selectable_label(sel, egui::RichText::new(text).size(13.0)).clicked() {
                        self.rep_win = Some(w.letter);
                    }
                    ui.add_space(2.0);
                }
            }

            ui.add_space(10.0);
            if self.rep_uefi {
                ui.label(field_text("目标分区（ESP）"));
            } else {
                ui.label(field_text("目标分区（系统分区 / 活动分区）"));
            }
            ui.add_space(4.0);
            if self.rep_uefi {
                if rep.esps.is_empty() {
                    banner(
                        ui,
                        "没有找到 EFI 系统分区（FAT32 + GPT 类型 …c12a7328… + \\EFI\\Microsoft\\Boot）。\
                         如果这台机器本来就是 BIOS 引导，把上面的“按 UEFI 模式修复”关掉再选下面的系统分区；\
                         UEFI 机器请确认 ESP 存在且以管理员身份运行。",
                        WARN_BG,
                        WARN_FG,
                    );
                } else {
                    for (i, e) in rep.esps.iter().enumerate() {
                        let line = format!("{}   {}   BCD {}", e.label(), e.position(), if e.has_bcd { "已存在" } else { "缺失" });
                        if ui
                            .selectable_label(
                                self.rep_esp == Some(i),
                                egui::RichText::new(line).size(13.0),
                            )
                            .clicked()
                        {
                            self.rep_esp = Some(i);
                        }
                        ui.add_space(2.0);
                    }
                    ui.add_space(4.0);
                    hint(
                        ui,
                        "ESP 平时没有盘符，修复时会自动挂一个（修完可再摘掉）；上面的“磁盘/分区”来自卷的 GPT 分区信息。",
                    );
                }
            } else {
                // BIOS：bcdboot 必须带 /s 指到活动分区，否则会写进“当前运行的系统分区”
                // ——在 PE 里就是 PE 自己的启动介质，改完重启毫无变化。
                if self.rep_sys_parts.is_empty() {
                    banner(
                        ui,
                        "没有找到带 bootmgr / \\Boot 的分区（BIOS 引导的“系统保留”分区常常没有盘符）。\
                         请直接在下面手输盘符，或在磁盘管理里给那个分区临时分配一个盘符。",
                        WARN_BG,
                        WARN_FG,
                    );
                } else {
                    for p in self.rep_sys_parts.clone() {
                        if ui
                            .selectable_label(
                                self.rep_sys == Some(p.letter),
                                egui::RichText::new(p.label()).size(13.0),
                            )
                            .clicked()
                        {
                            self.rep_sys = Some(p.letter);
                        }
                        ui.add_space(2.0);
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("手输盘符").size(12.5).color(TEXT_WEAK));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.rep_sys_manual)
                            .char_limit(1)
                            .desired_width(36.0),
                    );
                });
                ui.add_space(4.0);
                hint(
                    ui,
                    "BIOS 机器写的是“活动分区”（通常带 bootmgr 与 \\Boot 目录的那个小分区或系统盘）。\
                     不选也可以修，但会写到当前运行系统所在分区；PE 里务必选对。",
                );
            }
        });

        // —— 无效启动项（扫描时顺带体检出来的）——
        // 引导修复页的意义就是把“修不回来的东西”找出来：指向已删 VHD 的鬼条目
        // 平时看不出来，被选中只会报 0xc000000f，或者干脆进到别的系统里去。
        let bad_entries: Vec<bcd::HealthItem> = self
            .rep
            .as_ref()
            .map(|r| r.bad_entries.clone())
            .unwrap_or_default();
        if !bad_entries.is_empty() {
            ui.add_space(12.0);
            let mut del: Option<String> = None;
            card(ui, |ui| {
                card_title(
                    ui,
                    &format!("扫描发现的无效启动项（{} 条）", bad_entries.len()),
                );
                hint(
                    ui,
                    "下面这些 VHD 启动项有问题，最常见的是它指向的 vhdx 已经不在原路径。\
                     确认不再需要就删掉，留着只会占菜单、选错了还启动失败。",
                );
                let parents = bad_entries.iter().filter(|i| i.parent_of.is_some()).count();
                if parents > 0 {
                    ui.add_space(8.0);
                    banner(
                        ui,
                        &format!(
                            "其中 {parents} 条指向父盘（标红的）：该镜像已经差分出了子盘，\
                             启动进入它会把新内容写进父盘，子盘随即全部失效。\
                             这几条务必删掉，要进这个系统就加子盘的引导项。"
                        ),
                        BAD_BG,
                        BAD_FG,
                    );
                }
                ui.add_space(8.0);
                for it in &bad_entries {
                    let danger = it.parent_of.is_some();
                    ui.horizontal(|ui| {
                        let head = format!("{}  {}", it.id, it.title);
                        let color = if danger { BAD_FG } else { WARN_FG };
                        ui.label(egui::RichText::new(head).size(13.0).color(color));
                        if small_btn(ui, "删除").clicked() {
                            del = Some(it.id.clone());
                        }
                    });
                    for p in &it.problems {
                        if danger {
                            ui.label(egui::RichText::new(format!("· {p}")).size(12.0).color(BAD_FG));
                        } else {
                            hint(ui, &format!("· {p}"));
                        }
                    }
                    if let Some(v) = &it.vhd {
                        hint(ui, &format!("· BCD 里写的文件：{}", v.display()));
                    }
                    ui.add_space(6.0);
                }
            });
            if let Some(id) = del {
                // R-01：删 BCD 条目是破坏性动作，先让用户确认（默认取消）
                let ok = ask_yes_no(
                    "删除无效启动项",
                    &format!(
                        "即将从 BCD 删除启动项 {id}。\n\n\
                         删错可能导致某个系统无法从菜单进入（本操作会自动留一份 BCD 备份）。\n确定继续？"
                    ),
                );
                if !ok {
                    self.note(format!("[取消] 用户取消了删除无效启动项 {id}"));
                } else {
                    let store = self.bcd_store.clone();
                    self.bcd_loaded = false;
                    self.rep = None;
                    self.spawn("删除无效启动项", move || {
                        let mut log = Vec::new();
                        let r = bcd::with_change_log(
                            store.as_deref(),
                            &mut log,
                            &format!("删除无效启动项 {id}"),
                            || bcd::delete_entry(&id, store.as_deref()),
                        )
                        .map(|_| format!("已删除无效启动项 {id}（可用 BCD 备份还原）"))
                        .map_err(|e| e.to_string());
                        (log, r)
                    });
                }
            }
        }

        // —— 修复 ——
        ui.add_space(12.0);
        card(ui, |ui| {
            card_title(ui, "一键修复引导");
            hint(
                ui,
                "调用系统自带 bcdboot 重建引导文件与 BCD：UEFI 模式写到所选 ESP 的 \\EFI\\Microsoft\\Boot，\
                 BIOS 模式写到所选系统分区（活动分区）的 \\Boot，并补一步 bootsect 重写引导扇区。\
                 下面勾选的 VHDX 会在重建完成后自动补加进菜单（bcdboot 重建会重写 BCD，所以顺序必须是先重建再加）。",
            );
            ui.add_space(12.0);
            switch_row(ui, &mut self.rep_uefi, "按 UEFI 模式修复（关闭则写传统 BIOS 引导）");
            ui.add_space(12.0);
            // 7.7：目标分区未指定（自动判定）时的前置提示，防"写进 PE 自己启动介质"。
            // 扫描是进页面时异步跑的，还没回来也要把话说在前头，不能因为 rep 是 None 就不提示。
            if !self.rep_uefi && self.rep_sys.is_none() {
                let counts = match &self.rep {
                    Some(r) => format!(
                        "检测到 {} 套 Windows、{} 个 ESP。",
                        r.windows.len(),
                        r.esps.len()
                    ),
                    None => String::from("扫描结果还没出来，出来后这里会补上数量。"),
                };
                banner(
                    ui,
                    &format!(
                        "未指定目标分区：只会在“恰好 1 套 Windows 且没有 ESP”时自动选中，\
                         否则会写进当前运行系统的启动介质（在 PE 里就是 U 盘/光盘）。{counts}"
                    ),
                    WARN_BG,
                    WARN_FG,
                );
                ui.add_space(6.0);
            }
            ui.horizontal(|ui| {
                let ready = self.rep_win.is_some() && !self.busy;
                if primary(ui, ready, "开始修复").clicked() {
                    let win = self.rep_win;
                    let esp = self
                        .rep_esp
                        .and_then(|i| self.rep.as_ref().and_then(|r| r.esps.get(i).cloned()));
                    let uefi = self.rep_uefi;
                    // BIOS 的目标分区：手输优先，其次下拉选择（可能是 None，让 bcdboot 自己定）
                    let sys_letter = self
                        .rep_sys_manual
                        .trim()
                        .chars()
                        .next()
                        .filter(|c| c.is_ascii_alphabetic())
                        .map(|c| c.to_ascii_uppercase())
                        .or(self.rep_sys);
                    // 本次勾选的 VHDX：修复完后要补加进菜单（先加后修会被 bcdboot 覆盖）
                    let files: Vec<PathBuf> = self
                        .vhdx_files
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| self.vhdx_pick.get(*i).copied().unwrap_or(true))
                        .map(|(_, p)| p.clone())
                        .collect();
                    self.spawn_tx("修复引导", move |tx| {
                        let mut log = Vec::new();
                        let Some(w) = win else {
                            return (log, Err("没有选中要修复的系统".to_string()));
                        };
                        let mut target = if uefi {
                            esp.as_ref().and_then(|e| e.letter)
                        } else {
                            // BIOS 直接用手选/手输的系统分区，绝不留给 bcdboot 自己决定
                            sys_letter
                        };
                        if uefi && target.is_none() {
                            // 选中的 ESP 没有盘符：先按卷 GUID 挂，挂不上再退回 diskpart
                            let mut mounted = None;
                            if let Some(e) = &esp {
                                if let Some(l) = vhd_core::win::free_letter('S') {
                                    if vhd_core::win::mount_volume_to_letter(e.root(), l)
                                        && std::path::Path::new(&format!("{l}:\\EFI")).is_dir()
                                    {
                                        log.push(format!("ESP {} 已挂到 {l}:", e.root()));
                                        mounted = Some(l);
                                    }
                                }
                            }
                            let letter = match mounted {
                                Some(l) => Ok(l),
                                None => bcd::mount_esp('S'),
                            };
                            match letter {
                                Ok(l) => {
                                    if mounted.is_none() {
                                        log.push(format!("ESP 已挂到 {l}:"));
                                    }
                                    target = Some(l);
                                }
                                Err(e) => return (log, Err(format!("挂载 ESP 失败：{e}"))),
                            }
                        }
                        match bcd::repair_boot(w, target, uefi, &mut log) {
                            Ok(()) => {
                                // bcdboot 会重写目标分区上的 bootmgr/BCD。之前“先点全部加入、
                                // 再点开始修复”的顺序下，加好的条目会被重建过程吃掉，日志却只报
                                // “引导已重建”，用户看到菜单里没有。所以修复之后统一补加一遍。
                                let store = target
                                    .map(|l| {
                                        if uefi {
                                            format!("{l}:\\EFI\\Microsoft\\Boot\\BCD")
                                        } else {
                                            format!("{l}:\\Boot\\BCD")
                                        }
                                    })
                                    .map(PathBuf::from)
                                    .filter(|p| p.is_file());
                                if !files.is_empty() {
                                    log.push(format!(
                                        "[加入菜单] 引导已重建，补加勾选的 {} 个 VHD 启动项…",
                                        files.len()
                                    ));
                                    match bcd::add_vhdx_batch(&files, uefi, store.as_deref(), &mut log) {
                                        Ok((a, s)) => {
                                            log.push(format!("[加入菜单] 新增 {a} 个，跳过 {s} 个"));
                                        }
                                        Err(e) => log.push(format!("[加入菜单] 失败：{e}")),
                                    }
                                    // 回读确认，别只相信“已经写了”
                                    for f in &files {
                                        match bcd::find_vhd_entry(f, store.as_deref()) {
                                            Some(id) => {
                                                log.push(format!(
                                                    "[加入菜单] 已确认存在：{} -> {id}",
                                                    f.display()
                                                ));
                                                match bcd::in_display_order(&id, store.as_deref()) {
                                                    Ok(true) => log.push(
                                                        "[加入菜单] 该条目已在启动菜单里，开机可见"
                                                            .to_string(),
                                                    ),
                                                    Ok(false) => {
                                                        // 0.6.39：不在菜单里就当场归并修掉，
                                                        // 光报“看不到它”等于把活留给用户。
                                                        log.push(format!(
                                                            "[加入菜单] {id} 不在 displayorder 里，正在归并补入…"
                                                        ));
                                                        match bcd::ensure_in_display_order(
                                                            &id,
                                                            store.as_deref(),
                                                        ) {
                                                            Ok(()) => log.push(format!(
                                                                "[加入菜单] 已修正：{id} 在启动菜单里且只出现一次"
                                                            )),
                                                            Err(e) => log.push(format!(
                                                                "[加入菜单] 归并失败：{e}"
                                                            )),
                                                        }
                                                    }
                                                    Err(e) => {
                                                        log.push(format!("[加入菜单] 菜单检查失败：{e}"))
                                                    }
                                                }
                                            }
                                            None => log.push(format!(
                                                "[加入菜单] 回读没找到：{}（引导菜单里不会有这一项）",
                                                f.display()
                                            )),
                                        }
                                    }
                                }
                                // 修完立刻复查：引导修好了、但菜单里的 VHD 条目可能本来就写错
                                // （典型是 UEFI 机器上的 winload.exe），这一步把问题当场暴露出来。
                                log.push("[复查] 自动体检 VHD 启动项…".to_string());
                                match bcd::health_check(store.as_deref()) {
                                    Ok(items) => {
                                        for it in &items {
                                            for p in &it.problems {
                                                log.push(format!("[复查] {}：{p}", it.title));
                                            }
                                        }
                                        // “体检通过”只说明没查出问题，0 条 VHD 条目也算通过，
                                        // 所以这里把菜单里到底有几条 VHD 启动项一并报出来。
                                        // 必须按 displayorder 数：BCD 里的条目数 ≠ 开机菜单
                                        // 里能看到的条目数，拿 /enum /v 的全量数字去报会骗人。
                                        if let Ok(entries) = bcd::dump_all(store.as_deref()) {
                                            let mgr = bcd::boot_manager(&entries);
                                            let order = bcd::ordered_ids(mgr, &entries);
                                            let in_menu = order
                                                .iter()
                                                .filter(|id| {
                                                    entries.iter().any(|e| {
                                                        e.id.eq_ignore_ascii_case(id)
                                                            && e.val("device").starts_with("vhd=")
                                                    })
                                                })
                                                .count();
                                            let total_vhd = entries
                                                .iter()
                                                .filter(|e| e.val("device").starts_with("vhd="))
                                                .count();
                                            log.push(format!(
                                                "[复查] 启动菜单（displayorder）里共有 {in_menu} 条 VHD 启动项，\
                                                 BCD 数据库里共 {total_vhd} 条"
                                            ));
                                        }
                                        let n = items.len();
                                        log.push(if n == 0 {
                                            "[复查] 体检通过".to_string()
                                        } else {
                                            format!("[复查] {n} 条启动项有问题，已切到体检页")
                                        });
                                        let _ = tx.send(Msg::HealthChecked(items));
                                    }
                                    Err(e) => log.push(format!("[复查] 体检没跑起来：{e}")),
                                }
                                (
                                    log,
                                    Ok(format!(
                                        "{}: 引导已重建（{}）",
                                        w,
                                        if uefi { "UEFI" } else { "BIOS" }
                                    )),
                                )
                            }
                            Err(e) => (log, Err(e.to_string())),
                        }
                    });
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });

        // —— VHDX 加入引导菜单 ——
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("VHDX 加入引导菜单").size(15.0).strong().color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if secondary(ui, "重新扫描").clicked() {
                        self.load_vhdx();
                    }
                });
            });
            hint(ui, "扫描各个盘的 \\vhd 目录，把虚拟磁盘作为启动项挂到当前引导菜单里；已在菜单中的会自动跳过。");
            ui.add_space(10.0);

            if self.vhdx_files.is_empty() {
                ui.horizontal(|ui| {
                    if secondary(ui, "扫描 VHDX").clicked() {
                        self.load_vhdx();
                    }
                    ui.label(
                        egui::RichText::new("默认看每个盘的 \\vhd 目录")
                            .size(12.5)
                            .color(TEXT_WEAK),
                    );
                });
            } else {
                // 先把“父盘”挑出来：它们默认不勾、也不许勾，红字说明原因
                let blocked = self
                    .vhdx_child_of
                    .iter()
                    .filter(|c| c.is_some())
                    .count();
                if blocked > 0 {
                    banner(
                        ui,
                        &format!(
                            "下面有 {blocked} 个镜像已经差分出了子盘（标红的那几条），已禁止加入。\
                             父盘一旦启动进系统写了盘，子盘和它下面所有子盘会立刻失效；\
                             要加就加子盘的引导项。"
                        ),
                        BAD_BG,
                        BAD_FG,
                    );
                    ui.add_space(8.0);
                }
                for (i, p) in self.vhdx_files.iter().enumerate() {
                    let child = self.vhdx_child_of.get(i).cloned().flatten();
                    let is_parent = child.is_some();
                    ui.horizontal(|ui| {
                        let mut on = self.vhdx_pick.get(i).copied().unwrap_or(true) && !is_parent;
                        if is_parent {
                            // 关掉的开关 + 灰字，点不动
                            ui.add_enabled(false, egui::Checkbox::without_text(&mut on));
                        } else {
                            let _ = switch(ui, &mut on);
                        }
                        if i < self.vhdx_pick.len() {
                            self.vhdx_pick[i] = on;
                        }
                        let color = if is_parent { BAD_FG } else { TEXT };
                        ui.label(egui::RichText::new(p.display().to_string()).size(12.5).color(color));
                    });
                    if let Some(c) = child {
                        hint(
                            ui,
                            &format!(
                                "· 父盘：已差分出子盘 {}，启动进入它会写坏子盘，已禁止加入引导菜单。",
                                c.display()
                            ),
                        );
                    }
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if primary(ui, !self.busy, "全部加入引导菜单").clicked() {
                        let files: Vec<PathBuf> = self
                            .vhdx_files
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| self.vhdx_pick.get(*i).copied().unwrap_or(true))
                            .map(|(_, p)| p.clone())
                            .collect();
                        let uefi = self.rep_uefi;
                        self.spawn("加入引导菜单", move || {
                            let mut log = Vec::new();
                            let r = match bcd::add_vhdx_batch(&files, uefi, None, &mut log) {
                                Ok((a, s)) => Ok(format!("新增 {a} 个，跳过 {s} 个")),
                                Err(e) => Err(e.to_string()),
                            };
                            // 回读确认：写的动作“成功”不等于条目真的在菜单里
                            for f in &files {
                                match bcd::find_vhd_entry(f, None) {
                                    Some(id) => {
                                        log.push(format!("[确认] {} -> {id}", f.display()))
                                    }
                                    None => log.push(format!(
                                        "[确认] {} 回读没找到，菜单里不会有这一项",
                                        f.display()
                                    )),
                                }
                            }
                            (log, r)
                        });
                    }
                    if self.busy {
                        ui.spinner();
                    }
                });
                ui.add_space(6.0);
                hint(
                    ui,
                    "如果接下来还要点「开始修复」，请先修复再点这里（或直接点开始修复，本页会在重建引导后自动补加勾选项）——bcdboot 重建时会重写目标分区上的 BCD。",
                );
            }
        });
    }

// ---------------- 启动管理：BCD 智能编辑 / UEFI 启动序列 ----------------

    fn selected_entry(&self) -> Option<&bcd::EntryDetail> {
        let id = self.bcd_sel.as_ref()?;
        self.bcd_entries
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(id))
    }

    fn load_bcd(&mut self) {
        if self.bcd_loading {
            return;
        }
        self.bcd_loading = true;
        self.busy = true;
        // 运行中的 Windows 用实时存储；ESP 上那份 BCD 用盘符路径常常打不开（拒绝访问）
        //
        // PE 里没有实时存储，只能按盘符探测。探到多份时不再盲选第一份 —— 盘符顺序
        // 跟固件启动顺序没关系，选错了就是“界面显示成功、重启毫无变化”。
        // 0.6.29：候选已按「系统卷 / 系统盘所在磁盘 / 可移动介质」排过序，
        // 再把选中的那份是不是可疑，明明白白写进日志（旧电脑就是栽在 U 盘那份上）。
        let live = bcd::live_available();
        let stores = if live {
            Vec::new()
        } else {
            bcd::store_candidates()
        };
        let store = if live {
            None
        } else {
            self.bcd_store_pick
                .clone()
                .filter(|p| stores.iter().any(|s| s.path == *p))
                .or_else(|| stores.first().map(|s| s.path.clone()))
        };
        if self.bcd_store_pick.is_none() && stores.len() > 1 {
            self.note(format!(
                "[存储] 发现 {} 份 BCD，默认使用 {} —— 如果改完重启没变化，换另一份试试",
                stores.len(),
                store
                    .as_ref()
                    .map_or("（无）".to_string(), |p| p.display().to_string())
            ));
        }
        if let Some(c) = store
            .as_ref()
            .and_then(|p| stores.iter().find(|s| s.path == *p))
        {
            if c.suspicious() {
                self.note(format!(
                    "[警告] {} —— 这份在{}上，很可能不是固件实际启动的那份，\
                     改完重启没变化请换下面的存储重试",
                    c.label(),
                    if c.removable { "可移动介质" } else { "非系统盘" }
                ));
            }
        }
        self.bcd_stores = stores;
        self.bcd_store = store.clone();
        if !live && self.bcd_stores.is_empty() {
            // PE 里连一份 \Boot\BCD 都没找到：这时再去 bcdedit 不带 /store，只会拿到
            // “无法打开启动配置数据存储 / 系统找不到指定的文件”，把用户吓一跳。
            self.bcd_loading = false;
            self.busy = false;
            self.bcd_entries.clear();
            self.bcd_loaded = true;
            self.bcd_error = None;
            self.note(
                "[提示] 当前环境（PE）里没有找到 BCD 存储：所有盘符和无盘符卷上都没有 \
                 \\Boot\\BCD 或 \\EFI\\Microsoft\\Boot\\BCD。若这台机器的引导被删过，\
                 先用「引导修复 → 开始修复」跑一次 bcdboot 把它重建出来；新盘则先装好系统，\
                 或用「启动管理 → 新建 VHD 启动项」生成一份再来这里改。"
                    .to_string(),
            );
            return;
        }
        let all = self.bcd_show_all;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // 0.6.43：一律用 `/enum all /v` 取数。`/enum /v` 在 2026-12-21 现场没有列出
            // “正在运行的那条”（关掉「全部对象」后 C: 的 1809 从列表里消失），
            // 而“哪些在菜单里”我们自己按 displayorder 算（`bcd::menu_ids`），不靠它的输出范围。
            let _ = all;
            let r = bcd::dump_everything(store.as_deref()).map_err(|e| e.to_string());
            let _ = tx.send(Msg::BcdLoaded(r));
        });
    }

    fn load_fw(&mut self) {
        if self.fw_loading {
            return;
        }
        self.fw_loading = true;
        self.busy = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = bcd::dump_firmware().map_err(|e| e.to_string());
            let _ = tx.send(Msg::FwLoaded(r));
            // NVRAM 变量单独读：没权限时返回空表，不影响 bcdedit 那份
            let _ = tx.send(Msg::FwNvram(
                bcd::firmware_boot_entries(),
                bcd::nvram_next(),
            ));
        });
    }

    fn adopt_bcd(&mut self, v: Vec<bcd::EntryDetail>) {
        let mgr = bcd::boot_manager(&v).cloned();
        // bcd_order 只放**启动菜单里的**条目：上移/下移会把它整表写回 displayorder，
        // 混进菜单外的孤儿就等于把孤儿塞进菜单（0.6.43）。
        let (menu, unresolved) = bcd::menu_ids_checked(&v);
        self.bcd_menu_unresolved = unresolved;
        self.bcd_order = menu;
        if self.bcd_order.is_empty() {
            self.bcd_order = bcd::ordered_ids(mgr.as_ref(), &v);
        }
        // 实测版本：只有 device/osdevice 是分区盘符时才读得到内核版本
        self.bcd_ver = v
            .iter()
            .map(|e| {
                (
                    e.id.clone(),
                    bcd::probe_version(&e.val("device"), &e.val("osdevice")),
                )
            })
            .collect();
        if let Some(m) = &mgr {
            // BCD 里没有 timeout 时按工具的默认 6 秒显示（Windows 自己的默认是 30 秒）
            self.g_timeout = m.val("timeout").trim().parse().unwrap_or(6);
            self.g_menu = m.flag("displaybootmenu");
        }
        self.bcd_entries = v;
        // 现场排障用：把“读到了什么、菜单算出来几项、displayorder 每个元素命中没命中”
        // 写成短格式（只取 GUID 前 8 位），保证一行放得下，不被面板宽度截断。
        // 2026-12-21 折叠视图少条目的问题，就是靠这几行才能一句话定位。
        if let Some(m) = &mgr {
            let short = |id: &str| {
                id.trim_start_matches('{')
                    .split('-')
                    .next()
                    .unwrap_or(id)
                    .to_string()
            };
            let cap = 20usize;
            let ents: Vec<String> = self
                .bcd_entries
                .iter()
                .take(cap)
                .map(|e| short(&e.id))
                .collect();
            let mut ents_line = ents.join(" ");
            if self.bcd_entries.len() > cap {
                ents_line.push_str(" …");
            }
            self.note(format!(
                "[BCD] 条目 {} 条：{}",
                self.bcd_entries.len(),
                ents_line
            ));
            let menu: Vec<String> = self.bcd_order.iter().map(|i| short(i)).collect();
            self.note(format!(
                "[BCD] 菜单 {} 项：{}",
                menu.len(),
                if menu.is_empty() {
                    "（空）".to_string()
                } else {
                    menu.join(" ")
                }
            ));
            let dord: Vec<String> = m
                .display_order()
                .iter()
                .map(|t| {
                    let ok = self
                        .bcd_entries
                        .iter()
                        .any(|e| e.id.eq_ignore_ascii_case(t));
                    // 0.6.52：标记改 ASCII。PE 的字体集没有 ✓ 字形，日志里会渲染成方框
                    // （2026-12-22 Win7 现场：`顺序=aca58bf5□ c075b753□`），读不出对错。
                    format!("{}{}", short(t), if ok { "[OK]" } else { "[NG]" })
                })
                .collect();
            self.note(format!(
                "[BCD] 默认={} 顺序={}",
                short(&m.val("default")),
                if dord.is_empty() {
                    "（空）".to_string()
                } else {
                    dord.join(" ")
                }
            ));
            if unresolved > 0 {
                self.note(format!(
                    "[注意] displayorder 里有 {unresolved} 个元素指向不到任何条目（上面标 [NG] 的）：\
                     列表里会给它们留一行「读不到的菜单项」，可点「清掉失效项」修；\
                     「上移/下移」已暂停，避免整表写回把那条从菜单里抹掉"
                ));
            }
        }
        let keep = self
            .bcd_sel
            .clone()
            .filter(|id| self.bcd_entries.iter().any(|e| e.id.eq_ignore_ascii_case(id)));
        self.bcd_sel = keep.or_else(|| self.bcd_order.first().cloned());
        self.sync_edit();
    }

    fn adopt_firmware(&mut self, v: Vec<bcd::EntryDetail>) {
        let mgr = v
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case("{fwbootmgr}"))
            .cloned();
        self.fw_order = bcd::ordered_ids(mgr.as_ref(), &v);
        self.fw_entries = v;
        // 当前选中的是 NVRAM 行（nv:XXXX）就别被 bcdedit 那份结果覆盖掉
        if self.fw_sel.as_ref().is_some_and(|k| k.starts_with("nv:")) {
            return;
        }
        let keep = self
            .fw_sel
            .clone()
            .filter(|id| self.fw_entries.iter().any(|e| e.id.eq_ignore_ascii_case(id)));
        self.fw_sel = keep.or_else(|| self.fw_order.first().cloned());
    }

    /// 把选中条目的当前值灌进编辑缓冲。
    fn sync_edit(&mut self) {
        let Some(e) = self.selected_entry().cloned() else {
            return;
        };
        self.e_desc = e.description();
        self.e_device = e.device();
        self.e_path = e.path();
        self.e_locale = e.val("locale");
        self.e_testsigning = e.flag("testsigning");
        self.e_nointegrity = e.flag("nointegritychecks");
        self.e_winpe = e.flag("winpe");
        self.e_detecthal = e.flag("detecthal");
        self.e_safeboot = !e.val("safeboot").trim().is_empty();
    }

    fn edit_dirty(&self, cur: &bcd::EntryDetail) -> bool {
        self.e_desc != cur.description()
            || self.e_device != cur.device()
            || self.e_path != cur.path()
            || self.e_locale != cur.val("locale")
            || self.e_testsigning != cur.flag("testsigning")
            || self.e_nointegrity != cur.flag("nointegritychecks")
            || self.e_winpe != cur.flag("winpe")
            || self.e_detecthal != cur.flag("detecthal")
            || self.e_safeboot != !cur.val("safeboot").trim().is_empty()
    }

    /// 只写真正变了的元素，其余一律不碰。
    fn apply_entry(&mut self) {
        let Some(orig) = self.selected_entry().cloned() else {
            return;
        };
        let id = orig.id.clone();
        let store = self.bcd_store.clone();
        let mut sets: Vec<(&'static str, String)> = Vec::new();

        if self.e_desc != orig.description() {
            sets.push(("description", self.e_desc.trim().to_string()));
        }
        if self.e_device != orig.device() {
            let want = self.e_device.trim().to_string();
            // 只改 device 不动 osdevice 会做出“半成品”条目：加载器从 VHD 里起来，却按
            // osdevice 那个分区找 \Windows —— 结果选了 VHD 项，进的是另一个系统，
            // 而且界面上完全看不出异常（osdevice 没有输入框）。所以这里同步一次。
            let osd = orig.val("osdevice");
            let want_is_vhd = want.to_lowercase().contains("vhd=");
            if want_is_vhd && !osd.to_lowercase().contains("vhd=") {
                sets.push(("osdevice", want.clone()));
            }
            sets.push(("device", want));
        }
        if self.e_path != orig.path() {
            sets.push(("path", self.e_path.trim().to_string()));
        }
        if self.e_locale != orig.val("locale") {
            sets.push(("locale", self.e_locale.trim().to_string()));
        }
        for (key, want, had) in [
            ("testsigning", self.e_testsigning, orig.flag("testsigning")),
            ("nointegritychecks", self.e_nointegrity, orig.flag("nointegritychecks")),
            ("winpe", self.e_winpe, orig.flag("winpe")),
            ("detecthal", self.e_detecthal, orig.flag("detecthal")),
        ] {
            if want != had {
                sets.push((key, yn(want).to_string()));
            }
        }
        let had_safeboot = !orig.val("safeboot").trim().is_empty();
        if self.e_safeboot != had_safeboot {
            sets.push((
                "safeboot",
                if self.e_safeboot { "minimal" } else { "" }.to_string(),
            ));
        }

        if sets.is_empty() {
            self.note("没有需要保存的改动");
            return;
        }
        self.bcd_loaded = false;
        self.spawn("保存启动项", move || {
            let mut log = Vec::new();
            for (k, v) in &sets {
                if let Err(e) = bcd::set_element(&id, k, v, store.as_deref()) {
                    return (log, Err(format!("设置 {k} 失败：{e}")));
                }
                log.push(if v.is_empty() {
                    format!("已删除元素 {k}")
                } else {
                    format!("{k} = {v}")
                });
            }
            (log, Ok(format!("已保存 {id}")))
        });
    }

    fn apply_global(&mut self) {
        let store = self.bcd_store.clone();
        let timeout = self.g_timeout;
        let menu = self.g_menu;
        self.bcd_loaded = false;
        self.spawn("保存全局设置", move || {
            let mut log = Vec::new();
            if let Err(e) = bcd::set_timeout(timeout, store.as_deref()) {
                return (log, Err(e.to_string()));
            }
            log.push(format!("timeout = {timeout}"));
            if let Err(e) = bcd::set_display_menu(menu, store.as_deref()) {
                return (log, Err(e.to_string()));
            }
            log.push(format!("displaybootmenu = {}", if menu { "yes" } else { "no" }));
            (log, Ok("全局设置已保存".to_string()))
        });
    }

    fn move_selected(&mut self, up: bool) {
        if self.bcd_menu_unresolved > 0 {
            // 菜单列表比 displayorder 短：整表写回会把那条解析不到的从菜单里抹掉
            self.note(
                "[暂停] displayorder 里有解析不到的元素，先不改启动顺序（整表写回会把它从菜单里抹掉）。\
                 把日志里 [BCD] 那两行发出来即可定位"
                    .to_string(),
            );
            return;
        }
        let Some(id) = self.bcd_sel.clone() else {
            return;
        };
        let Some(i) = self.bcd_order.iter().position(|x| x.eq_ignore_ascii_case(&id)) else {
            return;
        };
        if up && i == 0 {
            return;
        }
        if !up && i + 1 >= self.bcd_order.len() {
            return;
        }
        let j = if up { i - 1 } else { i + 1 };
        self.bcd_order.swap(i, j);
        self.save_order();
    }

    fn save_order(&mut self) {
        let ids = self.bcd_order.clone();
        let store = self.bcd_store.clone();
        self.bcd_loaded = false;
        self.spawn("调整启动顺序", move || {
            match bcd::set_display_order(&ids, store.as_deref()) {
                Ok(()) => (vec![], Ok("启动顺序已更新".to_string())),
                Err(e) => (vec![], Err(e.to_string())),
            }
        });
    }

    fn ui_bcd(&mut self, ui: &mut egui::Ui) {
        if !self.bcd_loaded && !self.bcd_loading && !self.busy && self.bcd_error.is_none() {
            self.load_bcd();
        }

        ui.horizontal(|ui| {
            if seg_button(ui, self.bcd_sub == BcdSub::Editor, "BCD 编辑").clicked() {
                self.bcd_sub = BcdSub::Editor;
            }
            if seg_button(ui, self.bcd_sub == BcdSub::Firmware, "UEFI 启动序列").clicked() {
                self.bcd_sub = BcdSub::Firmware;
                if !self.fw_loaded && !self.fw_loading && !self.busy {
                    self.load_fw();
                }
            }
            if seg_button(ui, self.bcd_sub == BcdSub::Health, "体检").clicked() {
                self.bcd_sub = BcdSub::Health;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if link_button(ui, "重新读取").clicked() {
                    match self.bcd_sub {
                        BcdSub::Editor => {
                            self.bcd_loaded = false;
                            self.bcd_error = None;
                            self.load_bcd();
                        }
                        BcdSub::Firmware => {
                            self.fw_loaded = false;
                            self.load_fw();
                        }
                        BcdSub::Health => self.run_health(),
                    }
                }
                if self.bcd_sub == BcdSub::Editor
                    && seg_button(ui, self.bcd_show_all, "全部对象")
                        .on_hover_text("连菜单外的条目一起显示：继承/全局对象（{globalsettings} 这类）和被挤出菜单的孤儿启动项")
                        .clicked()
                {
                    self.bcd_show_all = !self.bcd_show_all;
                    self.bcd_loaded = false;
                }
                if self.bcd_loading || self.fw_loading {
                    ui.spinner();
                }
                if self.bcd_stores.len() > 1 {
                    // PE 里有多份 BCD：让人自己挑，选错那份等于白改
                    let cur = self
                        .bcd_store
                        .as_ref()
                        .map_or("（未选）".to_string(), |p| p.display().to_string());
                    egui::ComboBox::from_id_salt("bcd_store_pick")
                        .selected_text(egui::RichText::new(format!("存储：{cur}"))
                            .size(11.5)
                            .color(TEXT_WEAK))
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            let picks: Vec<bcd::StoreCandidate> = self.bcd_stores.clone();
                            for c in picks {
                                let sel = self.bcd_store.as_ref() == Some(&c.path);
                                let text = if c.suspicious() {
                                    egui::RichText::new(format!("{}（可能不是固件启动的那份）", c.label()))
                                        .color(egui::Color32::from_rgb(0xA4, 0x2B, 0x2B))
                                } else {
                                    egui::RichText::new(c.label())
                                };
                                if ui
                                    .selectable_label(sel, text)
                                    .on_hover_text("PE 里盘符顺序不代表固件启动顺序：优先选标着“系统卷/系统盘所在磁盘”的那份")
                                    .clicked()
                                {
                                    self.bcd_store_pick = Some(c.path.clone());
                                    self.bcd_loaded = false;
                                }
                            }
                        });
                } else {
                    let where_ = match &self.bcd_store {
                        Some(p) => format!("存储：{}", p.display()),
                        None => "存储：当前系统".to_string(),
                    };
                    ui.label(egui::RichText::new(where_).size(11.5).color(TEXT_WEAK));
                }
            });
        });

        ui.add_space(12.0);
        if let Some(err) = self.bcd_error.clone() {
            banner(
                ui,
                &format!(
                    "读取失败：{err}。BCD 需要管理员权限——请右键“以管理员身份运行”，或从 PE 里用 --store 指定离线存储。"
                ),
                egui::Color32::from_rgb(0xFD, 0xE7, 0xE9),
                egui::Color32::from_rgb(0xA4, 0x2B, 0x2B),
            );
            ui.add_space(12.0);
        }
        match self.bcd_sub {
            BcdSub::Editor => self.ui_bcd_editor(ui),
            BcdSub::Firmware => self.ui_firmware(ui),
            BcdSub::Health => self.ui_health(ui),
        }
    }

    /// 体检所有 VHD 启动项。只读判断，不改 BCD；要改由结果卡里的按钮触发。
    ///
    /// 必须后台跑：health_check 内部要起 bcdedit、还要读一遍各 VHD 头尾，
    /// 放绘制流程里就是“点一下界面定格一秒”。
    fn run_health(&mut self) {
        if self.health_loading {
            return;
        }
        self.health_loading = true;
        self.note("[开始] 体检 VHD 启动项");
        let store = self.bcd_store.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            match bcd::health_check(store.as_deref()) {
                Ok(items) => {
                    let _ = tx.send(Msg::HealthChecked(items));
                    // 再顺手查一遍启动管理器层面的悬空 resumeobject（0.6.50）。
                    // 多跑一次 bcdedit 只为拿对象表，体检本来就慢，这点开销可以忽略。
                    if let Ok(entries) = bcd::dump_everything(store.as_deref()) {
                        let r = bcd::dangling_resume_object(&entries);
                        let _ = tx.send(Msg::ResumeRef(r));
                    }
                }
                Err(e) => {
                    let _ = tx.send(Msg::HealthFailed(e.to_string()));
                }
            }
        });
    }

    /// 体检页：只读检查所有 VHD 启动项，问题列成清单；加载器路径可一键改。
    fn ui_health(&mut self, ui: &mut egui::Ui) {
        let items = self.health.clone();
        let store = self.bcd_store.clone();
        card(ui, |ui| {
            ui.label(
                egui::RichText::new("VHD 启动项体检")
                    .size(16.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "逐条检查：device/osdevice 是否都指向该 VHD、加载器 winload.efi/exe 与固件是否匹配、\
                     差分盘的父盘时间戳是否还对得上。只做判断，不改任何数据。",
                )
                .size(12.5)
                .color(TEXT_WEAK),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if primary(ui, !self.health_loading, "开始体检").clicked() {
                    self.run_health();
                }
                if self.health_loading {
                    ui.spinner();
                }
                if self.health_run {
                    ui.label(
                        egui::RichText::new(format!("上次结果：{} 条有问题", items.len()))
                            .size(12.0)
                            .color(if items.is_empty() { OK_GREEN } else { WARN_FG }),
                    );
                }
            });
        });

        if !self.health_run {
            return;
        }

        ui.add_space(12.0);
        let mut fix: Option<(String, bool, String)> = None;
        // 父盘项的行内“删掉这条”
        let mut del: Option<(String, String)> = None;
        card(ui, |ui| {
            if items.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "全部通过：设备指向正确，加载器与固件匹配，差分链有效。",
                    )
                    .size(13.0)
                    .color(OK_GREEN),
                );
                return;
            }
            let parents = items.iter().filter(|i| i.parent_of.is_some()).count();
            if parents > 0 {
                banner(
                    ui,
                    &format!(
                        "有 {parents} 条启动项指向父盘（下面标红的那几条）：这些盘已经差分出了子盘，\
                         一旦被启动进系统，写进去的内容会让子盘全部失效。建议现在就删掉它们，\
                         只留子盘的引导项。"
                    ),
                    BAD_BG,
                    BAD_FG,
                );
                ui.add_space(8.0);
            }
            for it in &items {
                let danger = it.parent_of.is_some();
                let head_color = if danger { BAD_FG } else { TEXT };
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(&it.title).size(14.0).strong().color(head_color));
                    ui.label(
                        egui::RichText::new(
                            it.id.trim_start_matches('{').split('-').next().unwrap_or(""),
                        )
                        .size(11.5)
                        .monospace()
                        .color(TEXT_WEAK),
                    );
                });
                if let Some(p) = &it.vhd {
                    ui.label(
                        egui::RichText::new(p.display().to_string())
                            .size(11.5)
                            .monospace()
                            .color(if danger { BAD_FG } else { TEXT_WEAK }),
                    );
                }
                for p in &it.problems {
                    ui.label(
                        egui::RichText::new(format!("· {p}"))
                            .size(12.5)
                            .color(if danger { BAD_FG } else { WARN_FG }),
                    );
                }
                if danger
                    && link_button(ui, "删掉这条父盘引导项")
                        .on_hover_text("只删这条启动项，不动任何 vhdx 文件")
                        .clicked()
                {
                    del = Some((it.id.clone(), it.title.clone()));
                }
                if let Some(want_efi) = it.fix_loader {
                    if link_button(
                        ui,
                        if want_efi { "改为 winload.efi" } else { "改为 winload.exe" },
                    )
                    .on_hover_text("只改加载器路径，不动 device/osdevice")
                    .clicked()
                    {
                        fix = Some((it.id.clone(), want_efi, it.title.clone()));
                    }
                }
                ui.add_space(10.0);
            }
            ui.label(
                egui::RichText::new(
                    "设备指向不对的建议删掉该条目重新添加；差分链失效（父盘被改过）只能删掉子盘重新差分。",
                )
                .size(11.5)
                .color(TEXT_WEAK),
            );
        });

        // 启动管理器层面的悬空引用（0.6.50）。这是“整个 store 的毛病”，不是某条 VHD 启动项的毛病，
        // 所以单开一张卡，不塞进上面的 HealthItem 列表。
        let mut go_resume: Option<(String, String)> = None;
        if let Some((dead, want)) = self.health_resume.clone() {
            let short = |g: &str| {
                g.trim_start_matches('{')
                    .split('-')
                    .next()
                    .unwrap_or(g)
                    .to_string()
            };
            let dead_s = short(&dead);
            ui.add_space(12.0);
            card(ui, |ui| {
                ui.label(
                    egui::RichText::new("启动管理器的悬空引用")
                        .size(14.0)
                        .strong()
                        .color(WARN_FG),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!(
                        "「启动管理器」的 resumeobject 指向 {dead_s}，但 BCD 里没有这个对象（悬空引用）。"
                    ))
                    .size(12.5)
                    .color(TEXT),
                );
                ui.label(
                    egui::RichText::new(
                        "不影响开机、不影响正常进系统：bootmgr 只有在尝试从休眠镜像恢复时才会用到它，\
                         指不到就按冷启动走。留着它的风险是别的工具照它去解析对象表时容易看花眼\
                         （旧版本的本工具就曾把这个死 GUID 写进过启动菜单）。",
                    )
                    .size(11.5)
                    .color(TEXT_WEAK),
                );
                ui.add_space(6.0);
                match &want {
                    Some(w) => {
                        let w_s = short(w);
                        if link_button(ui, &format!("把 resumeobject 指到 {w_s}"))
                            .on_hover_text("只改 {bootmgr} 的 resumeobject 这一个元素，不动启动菜单和默认项")
                            .clicked()
                        {
                            go_resume = Some((w.clone(), w_s));
                        }
                    }
                    None => {
                        ui.label(
                            egui::RichText::new(
                                "store 里没有加载器为 winresume.* 的恢复对象，没有可指的现成目标；\
                                 这项只能留着或手工处理。",
                            )
                            .size(11.5)
                            .color(TEXT_WEAK),
                        );
                    }
                }
            });
        }

        if let Some((target, target_s)) = go_resume {
            // 改元素 + 改完重新体检，都要起 bcdedit：放后台
            self.health_loading = true;
            self.bcd_loaded = false;
            let tx = self.tx.clone();
            let st = store.clone();
            self.note(format!(
                "[修正] 把启动管理器的 resumeobject 从悬空引用改指 {target_s}"
            ));
            std::thread::spawn(move || {
                match bcd::set_resume_object(&target, st.as_deref()) {
                    Ok(()) => {
                        // 回读断言：再枚举一次，悬空引用应消失
                        match bcd::dump_everything(st.as_deref()) {
                            Ok(entries) => {
                                let left = bcd::dangling_resume_object(&entries).is_some();
                                if left {
                                    let _ = tx.send(Msg::HealthFailed(
                                        "resumeobject 已写入，但回读仍是悬空引用".to_string(),
                                    ));
                                } else {
                                    let _ = tx.send(Msg::ResumeRef(None));
                                    match bcd::health_check(st.as_deref()) {
                                        Ok(items) => {
                                            let _ = tx.send(Msg::HealthChecked(items));
                                        }
                                        Err(e) => {
                                            let _ = tx.send(Msg::HealthFailed(e.to_string()));
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = tx.send(Msg::HealthFailed(e.to_string()));
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Msg::HealthFailed(format!("改 resumeobject 失败：{e}")));
                    }
                }
            });
        }

        if let Some((id, title)) = del {
            // R-01：体检页删“父盘引导项”同样是破坏性动作，先确认
            let ok = ask_yes_no(
                "删除父盘引导项",
                &format!(
                    "即将删除启动项 {id}「{title}」。\n\n\
                     如果这个条目是差分链的父盘，删掉后子盘也无法启动。\n确定继续？"
                ),
            );
            if !ok {
                self.note(format!("[取消] 用户取消了删除父盘引导项 {id}"));
            } else {
                // 删完工项再体检一遍，让用户看到红色条目真的没了
                self.health_loading = true;
                self.bcd_loaded = false;
                let tx = self.tx.clone();
                let st = store.clone();
                self.note(format!("[删除] 父盘引导项 {title}"));
                std::thread::spawn(move || {
                    match bcd::delete_entry(&id, st.as_deref()) {
                        Ok(()) => match bcd::health_check(st.as_deref()) {
                            Ok(items) => {
                                let _ = tx.send(Msg::HealthChecked(items));
                            }
                            Err(e) => {
                                let _ = tx.send(Msg::HealthFailed(e.to_string()));
                            }
                        },
                        Err(e) => {
                            let _ = tx.send(Msg::HealthFailed(format!("删除失败：{e}")));
                        }
                    }
                });
            }
        }

        if let Some((id, want_efi, title)) = fix {
            // 改加载器 + 改完重新体检，都要起 bcdedit：同样放后台，别冻界面。
            self.health_loading = true;
            self.bcd_loaded = false;
            let tx = self.tx.clone();
            self.note(format!(
                "[修正] 把 {title} 的加载器改为 {}",
                if want_efi { "winload.efi" } else { "winload.exe" }
            ));
            std::thread::spawn(move || {
                match bcd::fix_loader_path(&id, want_efi, store.as_deref()) {
                    Ok(()) => match bcd::health_check(store.as_deref()) {
                        Ok(items) => {
                            let _ = tx.send(Msg::HealthChecked(items));
                        }
                        Err(e) => {
                            let _ = tx.send(Msg::HealthFailed(e.to_string()));
                        }
                    },
                    Err(e) => {
                        let _ = tx.send(Msg::HealthFailed(format!("修正加载器失败：{e}")));
                    }
                }
            });
        }
    }

    fn ui_bcd_editor(&mut self, ui: &mut egui::Ui) {
        let default_id = bcd::boot_manager(&self.bcd_entries)
            .and_then(|m| m.guid_of("default"))
            .unwrap_or_default();

        // 先把列表数据算成纯字符串，绘制时不再持有 self 的借用
        // 副行必须能区分“同名但不同 GUID”的两条引导：显示 GUID 前 8 位 + VHD 文件名
        let dup_ids: Vec<String> = bcd::duplicate_pairs(&self.bcd_entries, &default_id)
            .into_iter()
            .map(|(_, d)| d)
            .collect();
        // displayorder 里有解析不到的元素时，折叠视图退回全量：宁可多显示几条，
        // 也不能把系统启动项藏起来（2026-12-21 现场就是被藏了）
        //
        // 0.6.48：不再退回全量 —— 占位行已经能把“菜单里有、BCD 里没有”的那条显示出来，
        // 默认项也会单独补一行，再退全量只会让菜单视图混进一堆继承对象（现场 14 条里有一半是）。
        let menu_view = bcd::view_ids(&self.bcd_entries, &self.bcd_order, self.bcd_show_all);
        // 0.6.47：折叠视图按 `displayorder` 逐条出行，**枚举不到对象的菜单元素也占一行**。
        // 否则“菜单里到底有几条、少的是一条什么”永远看不出来：现场那台机
        // displayorder 三个元素里有 1 个在 `/enum all /v` 里找不到对象，就只能被静默丢掉。
        let mut order_ids: Vec<String> = Vec::new();
        let mut phantoms: Vec<String> = Vec::new();
        for t in bcd::boot_manager(&self.bcd_entries)
            .map(|m| m.display_order())
            .unwrap_or_default()
        {
            let exists = self
                .bcd_entries
                .iter()
                .any(|e| e.id.eq_ignore_ascii_case(&t));
            if !exists && !phantoms.iter().any(|x: &String| x.eq_ignore_ascii_case(&t)) {
                phantoms.push(t.clone());
            }
            if !order_ids.iter().any(|x: &String| x.eq_ignore_ascii_case(&t)) {
                order_ids.push(t);
            }
        }
        // 默认项即使不在菜单里也补一行：开机跑的就是它，用户必须看得见、点得到
        // （这台机 default=50d55f5b 根本没进 displayorder，菜单里只有两条 VHDX）。
        if !default_id.is_empty()
            && self
                .bcd_entries
                .iter()
                .any(|e| e.id.eq_ignore_ascii_case(&default_id))
            && !order_ids
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&default_id))
        {
            order_ids.push(default_id.clone());
        }
        for id in &menu_view {
            if !order_ids.iter().any(|x: &String| x.eq_ignore_ascii_case(id)) {
                order_ids.push(id.clone());
            }
        }
        let in_menu = |id: &str| self.bcd_order.iter().any(|x| x.eq_ignore_ascii_case(id));

        // 每行 = (id, 标题, 副行, 是否 VHD, 是否默认, 是否重复, 系统对象身份)
        struct RowT {
            id: String,
            title: String,
            sub: String,
            is_vhd: bool,
            is_default: bool,
            is_dup: bool,
            sys: Option<&'static str>,
        }
        let rows: Vec<RowT> = order_ids
            .iter()
            .map(|id| {
                let short = |s: &str| {
                    s.trim_start_matches('{')
                        .split('-')
                        .next()
                        .unwrap_or(s)
                        .to_string()
                };
                if let Some(e) = self
                    .bcd_entries
                    .iter()
                    .find(|e| e.id.eq_ignore_ascii_case(id))
                {
                    let tail = bcd::entry_vhd_key(e).unwrap_or_default();
                    let file = tail.rsplit('\\').next().unwrap_or_default().to_string();
                    let short_id = short(&e.id);
                    // 0.6.51：Windows 自带对象（休眠恢复、内存诊断、各类设置）也在这张表里。
                    // 副行直接写明身份，别再让人猜“这条 Windows 10 是不是重复项”。
                    let sys = bcd::system_object_kind(e);
                    let mut sub = match (file.is_empty(), sys) {
                        (_, Some(kind)) => format!("{short_id} · {kind}"),
                        (true, None) => short_id,
                        (false, None) => format!("{short_id} · {file}"),
                    };
                    // 默认项却不在菜单里：这是“开机进它、菜单里却看不到它”的那种状态，
                    // 副行直接点明，别让人以为是列表画错了
                    if e.id.eq_ignore_ascii_case(&default_id) && !in_menu(&e.id) {
                        sub.push_str(" · 不在启动菜单");
                    }
                    RowT {
                        id: e.id.clone(),
                        title: e.title(),
                        sub,
                        is_vhd: e.is_vhd(),
                        is_default: e.id.eq_ignore_ascii_case(&default_id),
                        is_dup: dup_ids.iter().any(|d| d.eq_ignore_ascii_case(&e.id)),
                        sys,
                    }
                } else {
                    // 读不到的菜单项：占位一行，点它只提示、绝不去改 BCD
                    RowT {
                        id: id.clone(),
                        title: "（读不到的菜单项）".to_string(),
                        sub: format!("{} · 菜单里有，BCD 里枚举不到", short(id)),
                        is_vhd: false,
                        is_default: id.eq_ignore_ascii_case(&default_id),
                        is_dup: false,
                        sys: None,
                    }
                }
            })
            .collect();
        let dup_count = dup_ids.len();
        // 0.6.47：选中项 / 默认项到底在不在菜单里。现场那台机的 C: 系统条目就是
        // “default 指向它、displayorder 里却没有它”，于是开机菜单根本看不到它，
        // 工具列表也跟着少一条（不是显示 bug）。
        let sel_exists = self
            .bcd_sel
            .as_ref()
            .is_some_and(|id| self.bcd_entries.iter().any(|e| e.id.eq_ignore_ascii_case(id)));
        let sel_in_menu = self
            .bcd_sel
            .as_ref()
            .is_some_and(|id| self.bcd_order.iter().any(|x| x.eq_ignore_ascii_case(id)));

        let cur = self.selected_entry().cloned();
        let mut new_sel: Option<String> = None;
        let mut phantom_hit: Option<String> = None;
        let mut action: Option<&'static str> = None;

        // 两列都给显式高度：右栏详情是 ScrollArea，如果塞进高度 0 的 allocate_ui，
        // 滚动区只会拿到几十像素的可绘制高度，详情卡就被裁成一两行。
        // 列表高度直接吃满“卡片高度 - 底部按钮区”。
        // 0.6.48 曾按条件按钮块数量再往下扣 52px/块，结果现场（1024×768）连 4 行都放不下：
        // 那些按钮本来只是被页面滚出视口，不是被裁掉，扣高度纯属自伤，0.6.49 撤回。
        let col_h = ui.available_height().clamp(430.0, 760.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(306.0, col_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    card(ui, |ui| {
                        ui.set_width(282.0);
                        ui.set_min_height(col_h - 22.0);
                        egui::ScrollArea::vertical()
                            .id_salt("bcd_list")
                            .max_height(col_h - 112.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if rows.is_empty() {
                                    ui.label(
                                        egui::RichText::new(if self.bcd_loading {
                                            "正在读取…"
                                        } else {
                                            "没有读取到启动项"
                                        })
                                        .size(12.5)
                                        .color(TEXT_WEAK),
                                    );
                                }
                                for r in &rows {
                                    let selected = self
                                        .bcd_sel
                                        .as_ref()
                                        .is_some_and(|s| s.eq_ignore_ascii_case(&r.id));
                                    if entry_row(
                                        ui,
                                        RowView {
                                            selected,
                                            title: &r.title,
                                            sub: &r.sub,
                                            is_vhd: r.is_vhd,
                                            is_default: r.is_default,
                                            is_dup: r.is_dup,
                                            is_system: r.sys.is_some(),
                                        },
                                    )
                                    .clicked()
                                    {
                                        // 占位行（BCD 里枚举不到）不参与选中：没有对象可选，
                                        // 选中它只会让右栏空白
                                        if phantoms.iter().any(|p| p.eq_ignore_ascii_case(&r.id)) {
                                            phantom_hit = Some(r.id.clone());
                                        } else {
                                            new_sel = Some(r.id.clone());
                                        }
                                    }
                                }
                            });

                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if small_btn(ui, "上移").clicked() {
                                action = Some("up");
                            }
                            if small_btn(ui, "下移").clicked() {
                                action = Some("down");
                            }
                            if small_btn(ui, "设为默认").clicked() {
                                action = Some("default");
                            }
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if small_btn(ui, "复制").clicked() {
                                action = Some("copy");
                            }
                            if small_btn(ui, "删除").clicked() {
                                action = Some("delete");
                            }
                            if small_btn(ui, "备份").clicked() {
                                action = Some("backup");
                            }
                        });
                        if dup_count > 0 {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if small_btn(ui, &format!("清理重复 {dup_count}")).clicked() {
                                    action = Some("dedup");
                                }
                            });
                            ui.label(
                                egui::RichText::new("红线：同一 VHD 有多条引导，只保留一条")
                                    .size(11.0)
                                    .color(TEXT_WEAK),
                            );
                        }
                        // 选中的这条在 BCD 里存在、却不在 displayorder 里：
                        // 开机会菜单里看不到它（默认项就是它的话更明显），补进去即可
                        if sel_exists && !sel_in_menu {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if small_btn(ui, "补进启动菜单").clicked() {
                                    action = Some("menu_add");
                                }
                            });
                            ui.label(
                                egui::RichText::new("这条在 BCD 里有，但没进 displayorder")
                                    .size(11.0)
                                    .color(TEXT_WEAK),
                            );
                        }
                        // displayorder 里挂着指向不存在对象的元素：开机菜单会多一行点不进去的项
                        if !phantoms.is_empty() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if small_btn(ui, &format!("清掉失效项 {}", phantoms.len())).clicked() {
                                    action = Some("menu_prune");
                                }
                            });
                            ui.label(
                                egui::RichText::new("开机菜单会多一行点不进去的项")
                                    .size(11.0)
                                    .color(TEXT_WEAK),
                            );
                        }
                    });
                },
            );

            ui.add_space(4.0);
            // 右栏必须显式给定宽度和滚动高度：左栏 set_min_height(398) 之后，
            // 这里若用 available_height 只剩几十像素，详情卡会被压成一条。
            let right_w = ui.available_width().max(320.0);
            ui.allocate_ui_with_layout(
                egui::vec2(right_w, col_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("bcd_detail")
                        .auto_shrink([false, false])
                        .max_height(col_h)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            match &cur {
                None => {
                    card(ui, |ui| {
                        ui.label(
                            egui::RichText::new("左侧选择一个启动项，右侧可逐字段编辑。")
                                .size(13.0)
                                .color(TEXT_WEAK),
                        );
                    });
                }
                Some(e) => {
                    let dirty = self.edit_dirty(e);
                    card(ui, |ui| {
                        // 标题独占一行：卡片较窄时，和右侧按钮挤在一行会互相压字
                        ui.label(
                            egui::RichText::new(e.title())
                                .size(16.0)
                                .strong()
                                .color(TEXT),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if e.is_vhd() {
                                badge(ui, "VHD", ACCENT_DARK, ACCENT_SOFT);
                            }
                            if !default_id.is_empty()
                                && e.id.eq_ignore_ascii_case(&default_id)
                            {
                                badge(ui, "默认", OK_GREEN, egui::Color32::from_rgb(0xE6, 0xF4, 0xEA));
                            }
                            if dup_ids.iter().any(|d| d.eq_ignore_ascii_case(&e.id)) {
                                badge(ui, "重复", WARN_FG, WARN_BG);
                            }
                            if dirty {
                                badge(ui, "未保存", WARN_FG, WARN_BG);
                            }
                            if bcd::system_object_kind(e).is_some() {
                                badge(ui, "系统对象", TEXT_WEAK, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
                            }
                        });
                        // 0.6.51：系统对象在这里把身份和后果写清楚 —— 现场有人把它当“重复项”要删
                        if let Some(kind) = bcd::system_object_kind(e) {
                            ui.add_space(8.0);
                            let text = format!(
                                "这是 Windows 自带的「{kind}」，不是引导项：不在开机菜单里，\
                                 平时也看不到。删掉它不会让开机菜单变干净，只会丢掉对应功能\
                                 （例如删掉休眠恢复对象，休眠后就没法恢复现场），一般不要动。"
                            );
                            ui.label(
                                egui::RichText::new(text).size(12.0).color(TEXT_WEAK),
                            );
                            ui.add_space(6.0);
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if primary(ui, !self.busy && dirty, "保存修改").clicked() {
                                action = Some("save");
                            }
                            if link_button(ui, "还原").clicked() {
                                action = Some("revert");
                            }
                        });
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(&e.id)
                                .size(11.5)
                                .monospace()
                                .color(TEXT_WEAK),
                        );
                        if dup_ids.iter().any(|d| d.eq_ignore_ascii_case(&e.id)) {
                            ui.add_space(8.0);
                            banner(
                                ui,
                                "同一 VHD 有多条引导项：固件只会用其中一条，建议点左下“清理重复”只留一条。",
                                WARN_BG,
                                WARN_FG,
                            );
                        }
                        ui.add_space(12.0);

                        // 实测版本：标题是 BCD 里的描述文字，升级系统后不会自动变，
                        // 所以这里读一次系统盘 kernel 版本作为“真值”对照。
                        if let Some(p) = self
                            .bcd_ver
                            .iter()
                            .find(|(id, _)| id.eq_ignore_ascii_case(&e.id))
                            .map(|(_, p)| p.clone())
                        {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(field_text("实测版本"));
                                ui.label(
                                    egui::RichText::new(p.text()).size(12.5).color(TEXT),
                                );
                            });
                            if let bcd::VersionProbe::Known(v) = &p {
                                let actual = bcd::family_of(v);
                                if let Some(said) = title_family(&e.title()) {
                                    if said != actual {
                                        ui.add_space(8.0);
                                        banner(
                                            ui,
                                            &format!(
                                                "标题写的是 {said}，系统盘实测是 {actual}（{v}）。\
                                                 标题只是 BCD 里的一句描述，升级系统后不会自动改。"
                                            ),
                                            WARN_BG,
                                            WARN_FG,
                                        );
                                        if link_button(ui, "按实测改标题").clicked() {
                                            self.e_desc = retitle(&e.title(), actual);
                                        }
                                    }
                                }
                            }
                            ui.add_space(12.0);
                        }

                        field(ui, "菜单标题", "");
                        ui.add_sized(
                            [ui.available_width(), 32.0],
                            egui::TextEdit::singleline(&mut self.e_desc)
                                .margin(egui::Margin::symmetric(8, 6)),
                        );
                        ui.add_space(10.0);

                        field(ui, "启动设备", "partition=C: 或 vhd=[C:]\\vhd\\sys1.vhdx");
                        ui.add_sized(
                            [ui.available_width(), 32.0],
                            egui::TextEdit::singleline(&mut self.e_device)
                                .margin(egui::Margin::symmetric(8, 6)),
                        );
                        ui.add_space(10.0);

                        // 卡片较窄时两列会把长路径裁掉，改成逐项通栏
                        ui.label(field_text("启动文件"));
                        ui.add_sized(
                            [ui.available_width(), 32.0],
                            egui::TextEdit::singleline(&mut self.e_path)
                                .margin(egui::Margin::symmetric(8, 6)),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.label(field_text("系统语言"));
                            ui.add_space(8.0);
                            ui.add_sized(
                                [96.0, 30.0],
                                egui::TextEdit::singleline(&mut self.e_locale)
                                    .margin(egui::Margin::symmetric(8, 6)),
                            );
                        });

                        ui.add_space(14.0);
                        ui.label(field_text("启动开关"));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            switch_row(ui, &mut self.e_testsigning, "测试模式");
                            ui.add_space(12.0);
                            switch_row(ui, &mut self.e_nointegrity, "禁用完整性检查");
                            ui.add_space(12.0);
                            switch_row(ui, &mut self.e_winpe, "启动到 WinPE");
                        });
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            switch_row(ui, &mut self.e_detecthal, "检测 HAL");
                            ui.add_space(12.0);
                            switch_row(ui, &mut self.e_safeboot, "安全模式");
                        });
                    });

                    ui.add_space(12.0);
                    card(ui, |ui| {
                        ui.label(
                            egui::RichText::new("全局设置")
                                .size(15.0)
                                .strong()
                                .color(TEXT),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("菜单超时").size(12.5).color(TEXT_WEAK));
                            ui.add_sized(
                                [86.0, 30.0],
                                egui::DragValue::new(&mut self.g_timeout)
                                    .range(0..=999)
                                    .suffix(" 秒")
                                    .speed(1.0),
                            );
                            ui.add_space(16.0);
                            switch_row(ui, &mut self.g_menu, "显示启动菜单");
                        });
                        ui.add_space(4.0);
                        let default_title = self
                            .bcd_entries
                            .iter()
                            .find(|e| e.id.eq_ignore_ascii_case(&default_id)).map_or_else(|| "（未设置）".to_string(), |e| e.title());
                        ui.label(
                            egui::RichText::new(format!("默认启动项：{default_title}"))
                                .size(12.0)
                                .color(TEXT_WEAK),
                        );
                        ui.add_space(8.0);
                        if secondary(ui, "保存全局").clicked() {
                            action = Some("global");
                        }
                    });
                }
                            }
                        });
                },
            );
        });

        if let Some(id) = new_sel {
            self.bcd_sel = Some(id);
            self.sync_edit();
        }
        if let Some(p) = phantom_hit {
            self.note(format!(
                "[提示] {p} 挂在 displayorder 里，但 BCD 里枚举不到这条对象：\
                 开机时它可能显示成点不进去的一行，也可能被 bootmgr 直接跳过。先别删——用 \
                 bcdedit /enum all /v 对照一次，确认它到底是不存在、还是只是没被列出来"
            ));
        }

        ui.add_space(12.0);
        card(ui, |ui| {
            ui.label(
                egui::RichText::new("新建 VHD 启动项")
                    .size(15.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(8.0);
            // 这一行东西多（路径 + 浏览 + 菜单名 + 启动方式三选 + 添加），
            // 窗口窄时让它换行，不要裁掉右边的“添加”按钮。
            ui.horizontal_wrapped(|ui| {
                let w = (ui.available_width() - 560.0).max(160.0);
                ui.add_sized(
                    [w, 32.0],
                    egui::TextEdit::singleline(&mut self.mount_path)
                        .hint_text("C:\\vhd\\sys1.vhdx")
                        .margin(egui::Margin::symmetric(8, 6)),
                );
                if secondary_sized(ui, "浏览…", egui::vec2(84.0, 32.0)).clicked() {
                    match pick_existing() {
                        Pick::Got(p) => self.mount_path = p,
                        Pick::Cancelled => {}
                        Pick::Unavailable => self.open_browser(PathWant::Mount),
                    }
                }
                ui.add_sized(
                    [160.0, 32.0],
                    egui::TextEdit::singleline(&mut self.bcd_desc)
                        .hint_text("菜单名，留空自动生成")
                        .margin(egui::Margin::symmetric(8, 6)),
                );
                // 启动方式默认“自动”：UEFI 固件的 bootmgr 只认 winload.efi，
                // 手滑写成 winload.exe，重启就是“选中回车一闪退回菜单”。
                if seg_button(ui, self.bcd_efi_auto, "自动").clicked() {
                    self.bcd_efi_auto = true;
                }
                if seg_button(ui, !self.bcd_efi_auto && self.bcd_efi, "UEFI").clicked() {
                    self.bcd_efi_auto = false;
                    self.bcd_efi = true;
                }
                if seg_button(ui, !self.bcd_efi_auto && !self.bcd_efi, "BIOS").clicked() {
                    self.bcd_efi_auto = false;
                    self.bcd_efi = false;
                }
                if primary(ui, !self.busy, "添加").clicked() {
                    action = Some("add");
                }
            });
        });
        match action {
            Some("up") => self.move_selected(true),
            Some("down") => self.move_selected(false),
            Some("default") => {
                if let Some(id) = self.bcd_sel.clone() {
                    let store = self.bcd_store.clone();
                    self.bcd_loaded = false;
                    self.spawn("设置默认启动项", move || {
                        let mut log = Vec::new();
                        let r = bcd::with_change_log(
                            store.as_deref(),
                            &mut log,
                            &format!("设默认启动项 {id}"),
                            || bcd::set_default(&id, store.as_deref()),
                        )
                        .map(|_| format!("默认启动项已设为 {id}"))
                        .map_err(|e| e.to_string());
                        (log, r)
                    });
                }
            }
            Some("copy") => {
                if let Some(e) = self.selected_entry() {
                    let tmpl = e.id.clone();
                    let name = format!("{} 副本", e.title());
                    let store = self.bcd_store.clone();
                    self.bcd_loaded = false;
                    self.spawn("复制启动项", move || {
                        match bcd::copy_entry(&tmpl, &name, store.as_deref()) {
                            Ok(new_id) => (vec![], Ok(format!("已复制为 {new_id}"))),
                            Err(e) => (vec![], Err(e.to_string())),
                        }
                    });
                }
            }
            Some("delete") => {
                if let Some(e) = self.selected_entry() {
                    let id = e.id.clone();
                    // 0.6.51：系统对象（休眠恢复/内存诊断/各类设置）在这一步额外点名，
                    // 免得有人为了“让菜单干净”把它们删掉
                    let warn = match bcd::system_object_kind(e) {
                        Some(kind) => format!(
                            "⚠ 这是 Windows 自带的「{kind}」，不是启动项：删掉它不会影响开机菜单，\
                             但会丢掉对应功能（例如休眠恢复），而且系统更新后可能又冒出来。\n\n"
                        ),
                        None => String::new(),
                    };
                    // R-01：BCD 编辑器里删条目同样要二次确认
                    if !ask_yes_no(
                        "删除启动项",
                        &format!(
                            "{warn}即将删除 BCD 启动项 {id}「{}」。\n\n删错可能导致该系统无法从菜单进入。\n确定继续？",
                            e.title()
                        ),
                    ) {
                        self.note(format!("[取消] 用户取消了删除启动项 {id}"));
                    } else {
                        let store = self.bcd_store.clone();
                        self.bcd_loaded = false;
                        self.bcd_sel = None;
                        self.spawn("删除启动项", move || {
                            let mut log = Vec::new();
                            let r = bcd::with_change_log(
                                store.as_deref(),
                                &mut log,
                                &format!("删除启动项 {id}"),
                                || bcd::delete_entry(&id, store.as_deref()),
                            )
                            .map(|_| format!("已删除 {id}（可用备份还原）"))
                            .map_err(|e| e.to_string());
                            (log, r)
                        });
                    }
                }
            }
            Some("backup") => {
                let store = self.bcd_store.clone();
                // 以前写死成开发机路径 D:\DoubaoWork\vhd-onekey-rs\bcd-backup，
                // 别人机器上根本没这个目录，备份必然失败
                let dir = bcd_backup_dir();
                self.spawn("备份 BCD", move || match bcd::backup(&dir, store.as_deref()) {
                    Ok(p) => (vec![], Ok(format!("BCD 已备份到 {}", p.display()))),
                    Err(e) => (vec![], Err(e.to_string())),
                });
            }
            Some("save") => self.apply_entry(),
            Some("add") => {
                let p = PathBuf::from(self.mount_path.trim());
                let desc = self.bcd_desc.clone();
                // None = 让 vhd-bcd 按存储位置/固件自动判定 winload.efi / winload.exe
                let efi = if self.bcd_efi_auto { None } else { Some(self.bcd_efi) };
                let store = self.bcd_store.clone();
                self.bcd_loaded = false;
                self.spawn("添加启动项", move || {
                    let name = if desc.trim().is_empty() {
                        format!(
                            "Windows [{}]",
                            p.file_name()
                                .map_or_default(|s| s.to_string_lossy().to_string())
                        )
                    } else {
                        desc
                    };
                    let mut log = Vec::new();
                    let (chosen, why) = bcd::detect_efi(None, store.as_deref());
                    let chosen = efi.unwrap_or(chosen);
                    log.push(format!(
                        "[启动方式] {}（依据：{}）",
                        if chosen { "UEFI / winload.efi" } else { "BIOS / winload.exe" },
                        if efi.is_some() { "手动指定" } else { why }
                    ));
                    if efi.is_none() {
                        if let Some(warn) = bcd::efi_fallback_warning(why) {
                            log.push(format!("[警告] {warn}"));
                        }
                    }
                    if let Ok(vi) = vhd_core::vhd_info(&p) {
                        if vi.is_differencing() {
                            log.push(format!(
                                "[警告] 差分盘，父盘：{}",
                                vi.parent.unwrap_or_else(|| "（读不到）".into())
                            ));
                            log.push(
                                "差分盘必须在父盘完成首次启动/OOBE、干净关机之后创建；\
                                 父盘路径不能改；UEFI 下从差分盘原生启动有失败先例，\
                                 失败就改用“子盘直接挂成虚拟机硬盘”或 BIOS 机器验证。"
                                    .to_string(),
                            );
                            for problem in vhd_core::chain_problems(&p) {
                                log.push(format!("[警告] {problem}"));
                            }
                        }
                    }
                    match bcd::with_change_log(
                        store.as_deref(),
                        &mut log,
                        &format!("加入启动菜单 {}（{}）", p.display(), name),
                        || bcd::add_vhd_entry(&p, &name, efi, store.as_deref()),
                    ) {
                        Ok(id) => {
                            let problems = bcd::verify_vhd_entry(&id, &p, store.as_deref());
                            if problems.is_empty() {
                                log.push(format!("[校验] {id} 回读通过：device/osdevice 指向该 VHD，path 与固件匹配"));
                            } else {
                                for p2 in problems {
                                    log.push(format!("[校验失败] {p2}"));
                                }
                            }
                            match bcd::in_display_order(&id, store.as_deref()) {
                                Ok(true) => log.push(format!(
                                    "[菜单] {id} 已在启动菜单（displayorder）里，开机可见"
                                )),
                                Ok(false) => log.push(format!(
                                    "[菜单] 警告：{id} 不在 displayorder 里，开机菜单看不到它"
                                )),
                                Err(e) => log.push(format!("[菜单] 检查失败：{e}")),
                            }
                            if let Some(hint) =
                                bcd::cross_disk_boot_hint(&p, store.as_deref())
                            {
                                log.push(hint);
                            }
                            (
                                log,
                                Ok(format!("启动项 {id} 已写入 BCD（{name}）")),
                            )
                        }
                        Err(e) => (log, Err(e.to_string())),
                    }
                });
            }
            Some("dedup") => {
                let store = self.bcd_store.clone();
                self.bcd_loaded = false;
                self.spawn("清理重复启动项", move || {
                    let mut log = Vec::new();
                    match bcd::remove_duplicates(store.as_deref(), &mut log) {
                        Ok(0) => (log, Ok("没有发现重复项".to_string())),
                        Ok(n) => (log, Ok(format!("已清理 {n} 条重复引导"))),
                        Err(e) => (log, Err(e.to_string())),
                    }
                });
            }
            Some("revert") => self.sync_edit(),
            Some("global") => self.apply_global(),
            Some("menu_add") => self.fix_menu_order(true),
            Some("menu_prune") => self.fix_menu_order(false),
            _ => {}
        }
    }

    /// 重写 `displayorder`：剔除指向不存在对象的元素；`append_sel=true` 时把选中项补到末尾。
    ///
    /// 0.6.47：现场（2026-12-21 16:31 日志）那台机的 `default` 指向 `50d55f5b`，
    /// 而 `displayorder` 是 `50d55f5a(已不存在) 9ea29035 9ea29033` —— 结果开机菜单里
    /// **看不到系统条目本身**，工具列表也跟着少一条。这里只写“确实存在的条目”，
    /// 且宁可什么都不写，也不能写出空表。
    fn fix_menu_order(&mut self, append_sel: bool) {
        if bcd::boot_manager(&self.bcd_entries).is_none() {
            self.note("[失败] 没读到启动管理器（{bootmgr}），先点「重新读取」".to_string());
            return;
        }
        let (mut ids, dropped) = bcd::menu_repair_plan(&self.bcd_entries, None);
        let mut added = false;
        if append_sel {
            if let Some(sel) = self.bcd_sel.clone() {
                if !ids.iter().any(|x| x.eq_ignore_ascii_case(&sel)) {
                    let (with_sel, _) = bcd::menu_repair_plan(&self.bcd_entries, Some(&sel));
                    added = with_sel.len() > ids.len();
                    ids = with_sel;
                }
            }
        }
        if ids.is_empty() {
            self.note("[暂停] 算出来的启动菜单是空的，拒绝写回（会把整个菜单清掉）".to_string());
            return;
        }
        let store = self.bcd_store.clone();
        let dropped_n = dropped.len();
        let keep_n = ids.len();
        self.bcd_loaded = false;
        self.spawn("重写启动菜单", move || {
            let mut log = Vec::new();
            let r = bcd::with_change_log(
                store.as_deref(),
                &mut log,
                "重写 displayorder（剔除指向不存在对象的元素）",
                || bcd::set_display_order(&ids, store.as_deref()),
            );
            match r {
                Ok(_) => {
                    let mut s = format!("启动菜单已重写：{keep_n} 项");
                    if dropped_n > 0 {
                        s.push_str(&format!("，剔除失效 {dropped_n} 项"));
                    }
                    if added {
                        s.push_str("，并补进选中项");
                    }
                    (log, Ok(s))
                }
                Err(e) => (log, Err(e.to_string())),
            }
        });
    }

    fn ui_firmware(&mut self, ui: &mut egui::Ui) {
        // 主数据源是 NVRAM 的 Boot####（直读，不经过 bcdedit）。
        // 原因：有些机器上 `bcdedit /enum firmware` 直接报“无法打开启动配置数据存储 /
        // 系统找不到指定的文件”，而 BOOTICE 这类工具能列出启动项，就是因为它读 NVRAM。
        struct Row {
            key: String,
            title: String,
            sub: String,
            nv: Option<bcd::FwBootEntry>,
            entry: Option<bcd::EntryDetail>,
        }
        let use_nv = !self.fw_nvram.is_empty();
        let mut rows: Vec<Row> = Vec::new();
        if use_nv {
            for n in &self.fw_nvram {
                rows.push(Row {
                    key: format!("nv:{:04X}", n.index),
                    title: if n.description.is_empty() {
                        n.var()
                    } else {
                        n.description.clone()
                    },
                    sub: format!(
                        "{}{}",
                        if self.fw_next == Some(n.index) {
                            "下次启动 · "
                        } else {
                            ""
                        },
                        if n.file_path.is_empty() {
                            n.position()
                        } else {
                            device_tail(&n.file_path)
                        }
                    ),
                    nv: Some(n.clone()),
                    entry: None,
                });
            }
        } else if !self.fw_entries.is_empty() {
            for id in &self.fw_order {
                if let Some(e) = self
                    .fw_entries
                    .iter()
                    .find(|x| x.id.eq_ignore_ascii_case(id))
                {
                    let sub = device_tail(&e.device());
                    rows.push(Row {
                        key: e.id.clone(),
                        title: e.title(),
                        sub,
                        nv: None,
                        entry: Some(e.clone()),
                    });
                }
            }
        }
        let cur = self
            .fw_sel
            .as_ref()
            .and_then(|k| rows.iter().find(|r| &r.key == k));
        let nv_ready = self.nv_ok || use_nv;
        let mut new_flags: Option<(u16, bool, bool)> = None;
        let mut nv_active = cur.and_then(|r| r.nv.as_ref()).is_none_or(|n| n.active);
        let mut nv_hidden = cur.and_then(|r| r.nv.as_ref()).is_some_and(|n| n.hidden);
        let mut nv_sel_index: Option<u16> = cur.and_then(|r| r.nv.as_ref()).map(|n| n.index);

        let mut new_sel: Option<String> = None;
        let mut action: Option<&'static str> = None;

        hint(
            ui,
            "UEFI 启动序列直接读本机固件 NVRAM（BootOrder / Boot####），与上方“存储”里选的 BCD 文件无关；\
             即使 bcdedit 打不开存储，这里也能列出启动项。",
        );
        ui.add_space(8.0);

        let fw_col_h = ui.available_height().clamp(430.0, 760.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(306.0, fw_col_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    card(ui, |ui| {
                        ui.set_width(282.0);
                        ui.set_min_height(fw_col_h - 22.0);
                        egui::ScrollArea::vertical()
                            .id_salt("fw_list")
                            .max_height(fw_col_h - 100.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if rows.is_empty() {
                                    ui.label(
                                        egui::RichText::new(if self.fw_loading {
                                            "正在读取…"
                                        } else if !nv_ready {
                                            "读不到固件 NVRAM：请以管理员身份运行本工具"
                                        } else if use_nv {
                                            "固件 NVRAM 里没有启动项（BootOrder 为空）"
                                        } else {
                                            "没有读取到固件启动项（bcdedit 也读不到，见下方日志）"
                                        })
                                        .size(12.5)
                                        .color(TEXT_WEAK),
                                    );
                                }
                                for r in &rows {
                                    let selected = self
                                        .fw_sel
                                        .as_ref()
                                        .is_some_and(|s| s == &r.key);
                                    if entry_row(
                                        ui,
                                        RowView {
                                            selected,
                                            title: &r.title,
                                            sub: &r.sub,
                                            is_vhd: false,
                                            is_default: false,
                                            is_dup: false,
                                            is_system: false,
                                        },
                                    )
                                    .clicked()
                                    {
                                        new_sel = Some(r.key.clone());
                                    }
                                }
                            });
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if small_btn(ui, "上移").clicked() {
                                action = Some("up");
                            }
                            if small_btn(ui, "下移").clicked() {
                                action = Some("down");
                            }
                            if small_btn(ui, "下次启动").clicked() {
                                action = Some("next");
                            }
                            if small_btn(ui, "删除").clicked() {
                                action = Some("delete");
                            }
                        });
                    });
                },
            );

            ui.add_space(4.0);
            let fw_right_w = ui.available_width().max(320.0);
            ui.allocate_ui_with_layout(
                egui::vec2(fw_right_w, fw_col_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("fw_detail")
                        .auto_shrink([false, false])
                        .max_height(fw_col_h)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            match &cur {
                None => {
                    card(ui, |ui| {
                        ui.label(
                            egui::RichText::new("左侧选择一个固件启动项。")
                                .size(13.0)
                                .color(TEXT_WEAK),
                        );
                    });
                }
                Some(r) => {
                    let (title, subtitle) = match (&r.nv, &r.entry) {
                        (Some(n), _) => (
                            if n.description.is_empty() {
                                n.var()
                            } else {
                                n.description.clone()
                            },
                            n.var(),
                        ),
                        (None, Some(e)) => (e.title(), e.id.clone()),
                        _ => (String::new(), String::new()),
                    };
                    card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(&title)
                                    .size(16.0)
                                    .strong()
                                    .color(TEXT),
                            );
                            if let Some(n) = &r.nv {
                                let (fg, bg) = if n.active {
                                    (OK_GREEN, egui::Color32::from_rgb(0xE6, 0xF6, 0xE6))
                                } else {
                                    (WARN_FG, WARN_BG)
                                };
                                badge(ui, &n.attrs(), fg, bg);
                            }
                        });
                        ui.label(
                            egui::RichText::new(&subtitle)
                                .size(11.5)
                                .monospace()
                                .color(TEXT_WEAK),
                        );
                        ui.add_space(12.0);

                        match (&r.nv, &r.entry) {
                            (Some(n), _) => {
                                if !n.file_path.is_empty() {
                                    field(ui, "启动文件", "来自固件设备路径的 FilePath 节点");
                                    ui.label(
                                        egui::RichText::new(&n.file_path)
                                            .size(13.0)
                                            .monospace()
                                            .color(TEXT),
                                    );
                                    ui.add_space(12.0);
                                }
                                let pos = n.position();
                                if !pos.is_empty() {
                                    field(ui, "所在分区", "来自固件设备路径的硬盘节点");
                                    ui.label(
                                        egui::RichText::new(pos)
                                            .size(12.0)
                                            .monospace()
                                            .color(TEXT),
                                    );
                                    ui.add_space(12.0);
                                }
                                ui.add_space(2.0);
                                switch_row(ui, &mut nv_active, "有效（关掉等于禁用这一项）");
                                ui.add_space(6.0);
                                switch_row(ui, &mut nv_hidden, "隐藏（BIOS 菜单里不显示）");
                                nv_sel_index = Some(n.index);
                                if nv_active != n.active || nv_hidden != n.hidden {
                                    new_flags = Some((n.index, nv_active, nv_hidden));
                                }
                                if !n.nodes.is_empty() {
                                    ui.add_space(10.0);
                                    hint(
                                        ui,
                                        &format!("其余设备路径节点：{}（未展开）", n.nodes),
                                    );
                                }
                            }
                            (None, Some(e)) => {
                                field(ui, "启动文件", "从固件设备路径里取出");
                                let tail = device_tail(&e.device());
                                ui.label(
                                    egui::RichText::new(if tail.is_empty() {
                                        "（未解析）"
                                    } else {
                                        &tail
                                    })
                                    .size(13.0)
                                    .monospace()
                                    .color(TEXT),
                                );
                                ui.add_space(14.0);
                                banner(
                                    ui,
                                    "这条启动项是靠 bcdedit 列出来的，读不到 NVRAM \
                                     （以管理员身份运行才能直读 Boot####）。",
                                    WARN_BG,
                                    WARN_FG,
                                );
                            }
                            _ => {}
                        }
                    });
                }
            }
                        });   // ScrollArea
                },
            );
        });

        if let Some(id) = new_sel {
            self.fw_sel = Some(id);
        }

        match action {
            Some("up" | "down") => {
                let up = action == Some("up");
                if self.fw_nvram.is_empty() {
                    // 退化：只能通过 bcdedit 改顺序
                    if let Some(id) = self.fw_sel.clone() {
                        if let Some(i) =
                            self.fw_order.iter().position(|x| x.eq_ignore_ascii_case(&id))
                        {
                            let swap = (up && i > 0).then(|| i - 1).or_else(|| {
                                (!up && i + 1 < self.fw_order.len()).then(|| i + 1)
                            });
                            if let Some(j) = swap {
                                self.fw_order.swap(i, j);
                                let ids = self.fw_order.clone();
                                self.fw_loaded = false;
                                self.spawn("调整固件启动顺序", move || {
                                    match bcd::fw_set_order(&ids) {
                                        Ok(()) => (vec![], Ok("固件启动顺序已更新".to_string())),
                                        Err(e) => (vec![], Err(e.to_string())),
                                    }
                                });
                            }
                        }
                    }
                } else if let Some(idx) = nv_sel_index {
                    // 直改 NVRAM 的 BootOrder
                    let mut order: Vec<u16> =
                        self.fw_nvram.iter().map(|n| n.index).collect::<Vec<_>>();
                    if let Some(i) = order.iter().position(|&x| x == idx) {
                        let swap = (up && i > 0).then(|| i - 1).or_else(|| {
                            (!up && i + 1 < order.len()).then(|| i + 1)
                        });
                        if let Some(j) = swap {
                            order.swap(i, j);
                            self.reload_fw = true;
                            self.spawn("调整固件启动顺序", move || {
                                match bcd::nvram_set_order(&order) {
                                    Ok(()) => (vec![], Ok("固件启动顺序已更新（NVRAM）".to_string())),
                                    Err(e) => (vec![], Err(e.to_string())),
                                }
                            });
                        } else {
                            self.note(if up { "[提示] 已经是第一项" } else { "[提示] 已经是最后一项" });
                        }
                    } else {
                        self.note("[提示] 请先在左侧选择一个启动项");
                    }
                }
            }
            Some("next") => {
                if !self.fw_nvram.is_empty() {
                    if let Some(idx) = nv_sel_index {
                        // 已经是“下次启动”的项，再点一次就是取消
                        let clear = self.fw_next == Some(idx);
                        self.reload_fw = true;
                        self.spawn("指定下次启动项", move || {
                            match bcd::nvram_set_next(if clear { None } else { Some(idx) }) {
                                Ok(()) => (
                                    vec![],
                                    Ok(if clear {
                                        "已清除下次启动项".to_string()
                                    } else {
                                        format!("下次启动将进入 Boot{idx:04X}")
                                    }),
                                ),
                                Err(e) => (vec![], Err(e.to_string())),
                            }
                        });
                    } else {
                        self.note("[提示] 请先在左侧选择一个启动项");
                    }
                } else if let Some(id) = self.fw_sel.clone() {
                    self.spawn("指定下次启动项", move || match bcd::fw_set_next(&id) {
                        Ok(()) => (vec![], Ok(format!("下次启动将进入 {id}"))),
                        Err(e) => (vec![], Err(e.to_string())),
                    });
                }
            }
            Some("delete") => {
                if !self.fw_nvram.is_empty() {
                    if let Some(idx) = nv_sel_index {
                        // R-01：改 NVRAM 直接写固件变量，删错可能进不了系统
                        if !ask_yes_no(
                            "删除固件启动项",
                            &format!(
                                "即将从固件 NVRAM 删除 Boot{idx:04X}。\n\n\
                                 这是直接写固件变量，删错可能导致开机进不了系统。\n确定继续？"
                            ),
                        ) {
                            self.note(format!("[取消] 用户取消了删除 Boot{idx:04X}"));
                        } else {
                            self.fw_sel = None;
                            self.reload_fw = true;
                            self.spawn("删除固件启动项", move || {
                                match bcd::nvram_delete(idx) {
                                    Ok(()) => (vec![], Ok(format!("已删除 Boot{idx:04X}"))),
                                    Err(e) => (vec![], Err(e.to_string())),
                                }
                            });
                        }
                    }
                } else if let Some(id) = self.fw_sel.clone() {
                    // R-01：同上，bcd fw del 走 BCD 里的 firmware 条目删除
                    if !ask_yes_no(
                        "删除固件启动项",
                        &format!(
                            "即将删除固件启动项 {id}。\n\n\
                             这是直接改固件 NVRAM，删错可能导致开机进不了系统。\n确定继续？"
                        ),
                    ) {
                        self.note(format!("[取消] 用户取消了删除固件启动项 {id}"));
                    } else {
                        self.fw_sel = None;
                        self.reload_fw = true;
                        self.spawn("删除固件启动项", move || match bcd::fw_delete(&id) {
                            Ok(()) => (vec![], Ok(format!("已删除固件启动项 {id}"))),
                            Err(e) => (vec![], Err(e.to_string())),
                        });
                    }
                }
            }
            _ => {}
        }

        // 「有效 / 隐藏」切换最后写，避免和上面的顺序操作抢 NVRAM
        if let Some((idx, active, hidden)) = new_flags {
            self.reload_fw = true;
            self.spawn("修改启动项属性", move || {
                match bcd::nvram_set_flags(idx, active, hidden) {
                    Ok(()) => (
                        vec![],
                        Ok(format!(
                            "Boot{idx:04X} 已设为{}",
                            if active { "有效" } else { "禁用" }
                        )),
                    ),
                    Err(e) => (vec![], Err(e.to_string())),
                }
            });
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl App {
    /// 整套界面。eframe(wgpu) 与 soft.rs 的软件渲染共用这一份，
    /// 保证两种显示方式下的功能、布局完全一致。
    fn draw(&mut self, ctx: &egui::Context) {
        font_selfcheck(ctx);
        self.poll(ctx);

        // 仅供开发自测：没有管理员权限时用假数据检查列表/详情排版。
        #[cfg(debug_assertions)]
        if std::env::var_os("VHD1K_DEMO_BCD").is_some() && self.bcd_entries.is_empty() {
            self.bcd_entries = demo_entries();
            self.bcd_order = self.bcd_entries.iter().map(|e| e.id.clone()).collect();
            self.bcd_sel = Some(self.bcd_entries[0].id.clone());
            self.bcd_error = None;
            self.bcd_loaded = true;
            self.tab = Tab::Bcd;
            // 体检结果卡的排版也要能在无 BCD 权限时检查
            if std::env::var_os("VHD1K_DEMO_HEALTH").is_some() {
                self.health = vec![
                    bcd::HealthItem {
                        id: "{2e13e5d7-f88b-11f1-a094-00155d09c400}".into(),
                        title: "Windows [win10_V1.vhdx]".into(),
                        vhd: None,
                        problems: vec![
                            "加载器是 \\Windows\\system32\\winload.exe，但这台机器是 UEFI\
                             （BCD 存储在 EFI 分区上）：UEFI 的 bootmgr 只加载 winload.efi，\
                             选中该条目会一闪退回启动菜单"
                                .into(),
                        ],
                        fix_loader: Some(true),
                        parent_of: None,
                    },
                    bcd::HealthItem {
                        id: "{b1c2d3e4-0000-1111-2222-333344445555}".into(),
                        title: "Windows [win10_V2.vhdx]".into(),
                        vhd: None,
                        problems: vec![
                            "父盘在差分创建之后被改过：子盘记录 2026-12-15 10:00:00 UTC, \
                             父盘现在是 2026-12-15 11:00:00 UTC —— 这条差分链已失效\
                             （从子盘启动会被直接退回引导菜单），删掉子盘重新差分"
                                .into(),
                        ],
                        fix_loader: None,
                        parent_of: None,
                    },
                ];
                self.health_run = true;
            }
        }

        // ---------- 顶部临时提示（PE 里点「浏览…」、没选到文件等） ----------
        if let Some(msg) = current_flash() {
            egui::TopBottomPanel::top("flash")
                .frame(
                    egui::Frame::default()
                        .fill(egui::Color32::from_rgb(0xFF, 0xF6, 0xD8))
                        .inner_margin(egui::Margin::symmetric(14, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(msg)
                                .size(12.5)
                                .color(egui::Color32::from_rgb(0x7A, 0x4A, 0x00)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if secondary(ui, "知道了").clicked() {
                                clear_flash();
                            }
                        });
                    });
                });
            // 到期要自动消失，得来一帧
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        // ---------- 左侧导航 ----------
        egui::SidePanel::left("nav")
            .exact_width(212.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(CARD_BG)
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 18,
                        bottom: 14,
                    }),
            )
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("VHD(X) Tool").size(17.0).strong().color(TEXT));
                ui.add_space(2.0);
                ui.label(egui::RichText::new("vhd1k · 磁盘与引导工具").size(11.5).color(TEXT_WEAK));
                ui.add_space(18.0);

                for (tab, label) in [
                    (Tab::Create, "创建磁盘"),
                    (Tab::Diff, "差分磁盘"),
                    (Tab::Merge, "合并"),
                    (Tab::Mount, "挂载与空间"),
                    (Tab::Bcd, "启动管理"),
                    (Tab::Repair, "引导修复"),
                ] {
                    if nav_item(ui, self.tab == tab, label).clicked() {
                        let changed = self.tab != tab;
                        self.tab = tab;
                        // 每次进「启动管理」都重读一遍：别的页面（引导修复、一键装系统）
                        // 可能刚往 BCD 里写过东西，旧列表会让人以为“没加上”。
                        if changed && tab == Tab::Bcd {
                            if self.busy {
                                self.reload_bcd = true;
                            } else {
                                self.bcd_loaded = false;
                                self.load_bcd();
                            }
                        }
                    }
                    ui.add_space(2.0);
                }

                ui.add_space(10.0);
                if nav_item(ui, false, "关于").clicked() {
                    self.about_open = true;
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        egui::RichText::new(format!("版本 {} · 作者 yfg001-123", env!("CARGO_PKG_VERSION")))
                            .size(11.0)
                            .color(TEXT_WEAK),
                    );
                });
            });

        // ---------- 日志 ----------
        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(if self.log_open { 196.0 } else { 52.0 })
            .min_height(52.0)
            .frame(
                egui::Frame::default()
                    .fill(CARD_BG)
                    .inner_margin(egui::Margin {
                        left: 20,
                        right: 20,
                        top: 10,
                        bottom: 12,
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("日志").size(14.0).strong().color(TEXT));
                    ui.add_space(4.0);
                    badge(ui, &format!("{} 行", self.log.len()), TEXT_WEAK, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let arrow = if self.log_open { "收起" } else { "展开" };
                        if link_button(ui, arrow).clicked() {
                            self.log_open = !self.log_open;
                        }
                        if link_button(ui, "清空").clicked() {
                            self.log.clear();
                            crate::log_line("[界面] 日志面板已清空（日志文件保留完整记录）");
                        }
                        if link_button(ui, "复制").clicked() {
                            ui.ctx().copy_text(self.log.join("\n"));
                        }
                        if link_button(ui, "打开日志").clicked() {
                            match crate::open_log() {
                                Ok(()) => self.note(format!("[日志] 已打开 {}", crate::log_display())),
                                Err(p) => {
                                    ui.ctx().copy_text(p.clone());
                                    self.note(format!("[日志] 打不开记事本，路径已复制到剪贴板：{p}"));
                                }
                            }
                        }
                        if link_button(ui, "错误日志").clicked() {
                            if !crate::err_exists() {
                                self.note("[错误日志] 这一轮还没有报错，所以文件还没生成");
                            } else {
                                match crate::open_err() {
                                    Ok(()) => {
                                        self.note(format!("[错误日志] 已打开 {}", crate::err_display()))
                                    }
                                    Err(p) => {
                                        ui.ctx().copy_text(p.clone());
                                        self.note(format!(
                                            "[错误日志] 打不开记事本，路径已复制到剪贴板：{p}"
                                        ));
                                    }
                                }
                            }
                        }
                        if link_button(ui, "日志文件夹").clicked() {
                            match crate::open_log_dir() {
                                Ok(()) => self.note(format!(
                                    "[日志] 已打开日志所在文件夹 {}",
                                    crate::log_dir_display()
                                )),
                                Err(p) => {
                                    ui.ctx().copy_text(p.clone());
                                    self.note(format!(
                                        "[日志] 打不开资源管理器，路径已复制到剪贴板：{p}"
                                    ));
                                }
                            }
                        }
                        if self.busy {
                            ui.spinner();
                            ui.label(egui::RichText::new("处理中…").size(12.5).color(TEXT_WEAK));
                        }
                    });
                });

                if self.log_open {
                    ui.add_space(8.0);
                    egui::Frame::default()
                        .fill(CONSOLE_BG)
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let h = (ui.available_height() - 4.0).max(60.0);
                            // 只铺可见的那几行：以前每帧把几百行全排一遍，
                            // egui 的排版是全量做的，行数一多界面就跟着发滞。
                            let row_h = ui
                                .fonts(|f| f.row_height(&egui::FontId::monospace(12.0)));
                            ui.spacing_mut().item_spacing.y = 0.0;
                            egui::ScrollArea::both()
                                .stick_to_bottom(true)
                                .auto_shrink([false, false])
                                .max_height(h)
                                .show_rows(ui, row_h, self.log.len(), |ui, range| {
                                    for i in range {
                                        let line = &self.log[i];
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line)
                                                    .monospace()
                                                    .size(12.0)
                                                    .color(log_color(line)),
                                            )
                                            // 长行不折行：折了行高就不再统一，虚拟滚动会错位；
                                            // 要看全就横向滚，或者「复制」「打开日志」。
                                            .wrap_mode(egui::TextWrapMode::Extend)
                                            .selectable(false),
                                        );
                                    }
                                });
                        });
                }
            });

        // ---------- 内容区 ----------
        let (title, subtitle) = match self.tab {
            Tab::Create => (
                "创建磁盘",
                "新建 VHD / VHDX 虚拟磁盘，可选直接建分区并格式化。",
            ),
            Tab::Diff => (
                "差分磁盘",
                "基于现有虚拟磁盘派生一层可丢弃的写入层，用于测试与还原。",
            ),
            Tab::Merge => ("合并", "把子盘的写入合并回父盘，让改动真正落地。"),
            Tab::Mount => (
                "挂载与空间",
                "挂载/分离虚拟磁盘，并管理动态盘的空间占用。",
            ),
            Tab::Bcd => ("启动管理", "查看并逐字段编辑 BCD 启动项与 UEFI 固件启动序列。"),
            Tab::Repair => (
                "引导修复",
                "自动修复 Win10 / Win11 引导，并把 VHDX 加进现有引导菜单。",
            ),
        };

        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(PAGE_BG)
                    .inner_margin(egui::Margin {
                        left: 24,
                        right: 24,
                        top: 18,
                        bottom: 14,
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(title).size(23.0).strong().color(TEXT));
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new(subtitle).size(12.5).color(TEXT_WEAK));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.is_admin {
                            badge(
                                ui,
                                "管理员",
                                OK_GREEN,
                                egui::Color32::from_rgb(0xE6, 0xF4, 0xEA),
                            );
                        } else {
                            badge(
                                ui,
                                "非管理员",
                                egui::Color32::from_rgb(0xA4, 0x2B, 0x2B),
                                egui::Color32::from_rgb(0xFD, 0xE7, 0xE9),
                            );
                            // UAC 未提升：BCD/diskpart 一律“拒绝访问”，这里给个一键提权的入口
                            if link_button(ui, "以管理员身份重新启动").clicked() {
                                if core::win::relaunch_as_admin() {
                                    std::process::exit(0);
                                } else {
                                    self.note("[失败] 提权启动被取消，请右键程序 -> 以管理员身份运行");
                                }
                            }
                        }
                    });
                });

                ui.add_space(16.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match self.tab {
                            Tab::Create => self.ui_create(ui),
                            Tab::Diff => self.ui_diff(ui),
                            Tab::Merge => self.ui_merge(ui),
                            Tab::Mount => self.ui_mount(ui),
                            Tab::Bcd => self.ui_bcd(ui),
                            Tab::Repair => self.ui_repair(ui),
                        }
                    });
            });

        self.ui_browser(ctx);
        self.ui_about(ctx);
    }
}

// ---------------- 关于窗口 ----------------

impl App {
    /// 系统文件对话框用不了时，打开内置浏览器。
    ///
    /// `start` 只是给个起始目录（取字段所在目录），给不出就从第一个盘符开始。
    fn open_browser(&mut self, want: PathWant) {
        let (title, exts, save, start): (&str, Vec<&str>, Option<String>, String) = match want {
            PathWant::Create => (
                "保存虚拟磁盘到",
                vec!["vhdx", "vhd"],
                Some("win11.vhdx".to_string()),
                self.path.clone(),
            ),
            PathWant::DiffParent => (
                "选择父盘",
                vec!["vhdx", "vhd"],
                None,
                self.parent.clone(),
            ),
            PathWant::MergeChild => (
                "选择要合并的子盘",
                vec!["vhdx", "vhd"],
                None,
                self.merge_child.clone(),
            ),
            PathWant::Mount => (
                "选择虚拟磁盘",
                vec!["vhdx", "vhd"],
                None,
                self.mount_path.clone(),
            ),
            PathWant::InstSrc => (
                "选择 Windows 安装源",
                vec!["iso", "wim", "esd"],
                None,
                self.inst_src.clone(),
            ),
        };
        let start_dir = std::path::Path::new(start.trim())
            .parent()
            .map(|p| p.display().to_string());
        set_flash("这个环境打不开系统的文件对话框，已改用内置文件浏览器（可以直接点目录和文件）。");
        self.browser = Some((
            want,
            filebrowse::Browser::new(title, &exts, save.as_deref(), start_dir.as_deref()),
        ));
    }

    /// 把选好的路径写回对应字段。
    fn apply_path(&mut self, want: PathWant, v: String) {
        match want {
            PathWant::Create => self.path = v,
            PathWant::DiffParent => self.parent = v,
            PathWant::MergeChild => self.merge_child = v,
            PathWant::Mount => self.mount_path = v,
            PathWant::InstSrc => {
                self.inst_src = v;
                self.inst_list.clear();
                self.inst_index = 0;
            }
        }
    }

    /// 内置浏览器窗口（只有系统对话框用不了时才出现）。
    fn ui_browser(&mut self, ctx: &egui::Context) {
        let Some((want, mut b)) = self.browser.take() else {
            return;
        };
        let mut open = true;
        // 点「确定」/双击文件后要立刻关窗；不能复用 `open`，它正被 .open() 借用着
        let mut done = false;
        let mut chosen: Option<PathBuf> = None;
        let title = b.title.clone();
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(660.0)
            .min_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .frame(
                egui::Frame::default()
                    .fill(CARD_BG)
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(16, 14)),
            )
            .show(ctx, |ui| {
                match b.show(ui) {
                    filebrowse::Action::Chosen(p) => {
                        chosen = Some(p);
                        done = true;
                    }
                    // 点「取消」等于放弃这次选择：窗口关掉，字段不动
                    filebrowse::Action::Cancel => done = true,
                    filebrowse::Action::None => {}
                }
            });
        if let Some(p) = chosen {
            self.apply_path(want, p.display().to_string());
        } else if open && !done {
            self.browser = Some((want, b));
        }
    }

    fn ui_about(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let mut open = self.about_open;
        egui::Window::new("关于")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(480.0)
            .frame(
                egui::Frame::default()
                    .fill(CARD_BG)
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(20, 16)),
            )
            .show(ctx, |ui| {
                ui.set_width(470.0);
                ui.label(
                    egui::RichText::new("VHD(X) Tool")
                        .size(19.0)
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    badge(ui, &format!("版本 {}", env!("CARGO_PKG_VERSION")), ACCENT_DARK, ACCENT_SOFT);
                    badge(ui, "作者 yfg001-123", TEXT_WEAK, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
                });
                ui.add_space(12.0);

                // 上面已经有「VHD(X) Tool」标题和版本/作者徽章，正文不再重复这三行。
                let mut txt = String::from("【使用许可】\n\
                     本工具完全免费，可自由复制、分发，个人或企业内部使用均不收费。\n\
                     但请勿反编译、逆向工程、脱壳、修改二进制或注入代码；\n\
                     请勿删除或篡改程序内的作者、版本信息，也请勿改名后冒充原创发布；\n\
                     重新打包分发时请保留本说明与原始程序完整性。\n\
                     \n\
                     【免责声明】\n\
                     1. 本工具涉及虚拟磁盘（VHD/VHDX）、分区、引导（BCD / UEFI 固件）、\n\
                     引导修复与页面文件等系统级操作，属于高风险行为，可能导致系统无法启动、\n\
                     分区损坏或数据丢失。使用前请务必备份重要数据与引导配置。\n\
                     2. 程序按“现状”提供，不附带任何明示或暗示担保，包括但不限于\n\
                     适销性、特定用途适用性与无侵权担保。\n\
                     3. 因使用或无法使用本工具造成的任何直接、间接、偶然或后果性损失\n\
                     （含数据丢失、业务中断、设备损坏），作者不承担任何责任。\n\
                     4. 请在虚拟机或 PE 环境中充分验证后再操作生产环境，风险自负。\n\
                     5. 本工具与 Microsoft 公司无任何关联，Windows、VHD、BCD 等\n\
                     名称与商标归其各自权利人所有。");
                if self.integrity == core::integrity::Integrity::Modified {
                    ui.label(
                        egui::RichText::new(
                            "【注意】程序文件已被修改，不是原始发布版本，请从官方发布包重新获取",
                        )
                        .color(egui::Color32::from_rgb(0xB4, 0x1C, 0x1C))
                        .size(12.0),
                    );
                    ui.add_space(6.0);
                }
                egui::ScrollArea::vertical()
                    .id_salt("about_text")
                    .max_height(300.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut txt)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY)
                                .desired_rows(18),
                        );
                    });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("关闭").clicked() {
                        self.about_open = false;
                    }
                    if ui.button("打开日志").clicked() {
                        match crate::open_log() {
                            Ok(()) => self.note(format!("[日志] 已打开 {}", crate::log_display())),
                            Err(p) => {
                                ui.ctx().copy_text(p.clone());
                                self.note(format!("[日志] 打不开记事本，路径已复制到剪贴板：{p}"));
                            }
                        }
                    }
                    if ui.button("错误日志").clicked() {
                        if !crate::err_exists() {
                            self.note("[错误日志] 还没有记录过报错，文件未生成");
                        } else {
                            match crate::open_err() {
                                Ok(()) => {
                                    self.note(format!("[错误日志] 已打开 {}", crate::err_display()))
                                }
                                Err(p) => {
                                    ui.ctx().copy_text(p.clone());
                                    self.note(format!(
                                        "[错误日志] 打不开记事本，路径已复制到剪贴板：{p}"
                                    ));
                                }
                            }
                        }
                    }
                    if ui.button("日志文件夹").clicked() {
                        match crate::open_log_dir() {
                            Ok(()) => self.note(format!(
                                "[日志] 已打开日志所在文件夹 {}",
                                crate::log_dir_display()
                            )),
                            Err(p) => {
                                ui.ctx().copy_text(p.clone());
                                self.note(format!("[日志] 打不开资源管理器，路径已复制到剪贴板：{p}"));
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        hint(ui, &self.integrity.describe());
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "日志：{}（同目录另有 错误日志.log）",
                                    crate::log_display()
                                ))
                                .size(11.5)
                                .color(TEXT_WEAK),
                            )
                            .truncate(),
                        );
                    });
                });
            });
        if !open {
            self.about_open = false;
        }
    }
}

// ---------------- 样式与控件 ----------------

/// 全局视觉：Win11 亮色、圆角、8px 网格间距。
fn install_style(ctx: &egui::Context) {
    use egui::{FontFamily, FontId, TextStyle};

    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Heading, FontId::new(22.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    style.spacing.menu_margin = egui::Margin::same(6);

    let mut v = egui::Visuals::light();
    v.panel_fill = PAGE_BG;
    v.window_fill = CARD_BG;
    v.extreme_bg_color = egui::Color32::from_rgb(0xFC, 0xFC, 0xFC);
    v.faint_bg_color = egui::Color32::from_rgb(0xF7, 0xF7, 0xF7);
    v.selection.bg_fill = Color32Mix::mix(CARD_BG, ACCENT, 0.22);

    v.widgets.noninteractive.bg_fill = CARD_BG;
    v.widgets.noninteractive.weak_bg_fill = CARD_BG;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0f32, BORDER);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0f32, TEXT);
    v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);

    v.widgets.inactive.bg_fill = CARD_BG;
    v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0xFB, 0xFB, 0xFB);
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0f32, egui::Color32::from_rgb(0xD8, 0xD8, 0xD8));
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0f32, TEXT);
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(6);

    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(0xF6, 0xF9, 0xFD);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0xF0, 0xF6, 0xFC);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0f32, ACCENT.gamma_multiply(0.55));
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0f32, TEXT);
    v.widgets.hovered.corner_radius = egui::CornerRadius::same(6);

    v.widgets.active.bg_fill = ACCENT_SOFT;
    v.widgets.active.weak_bg_fill = ACCENT_SOFT;
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0f32, ACCENT);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0f32, TEXT);
    v.widgets.active.corner_radius = egui::CornerRadius::same(6);

    v.window_corner_radius = egui::CornerRadius::same(10);
    v.menu_corner_radius = egui::CornerRadius::same(8);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: egui::Color32::from_black_alpha(40),
    };
    v.popup_shadow = v.window_shadow;
    style.visuals = v;
    // 动画每次都要求连续重绘；软件渲染（PE 里没显卡驱动）跟不上，
    // 弹窗会长时间停在半透明淡入状态。直接关掉动画，界面立刻到位。
    style.animation_time = 0.0;

    ctx.set_style(style);
}

/// 颜色插值小工具（t=0 取 a，t=1 取 b）。
struct Color32Mix;
impl Color32Mix {
    fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
        let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
        egui::Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
    }
}

/// 白色圆角卡片，内容自带内边距。
/// BCD 备份目录：优先“文档\VHDXTool\bcd-backup”，没有文档目录就放 exe 旁边。
fn bcd_backup_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Documents").join("VHDXTool").join("bcd-backup");
        if p.parent().is_some_and(|d| d.exists()) {
            return p;
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("bcd-backup")))
        .unwrap_or_else(|| PathBuf::from("bcd-backup"))
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::default()
        .fill(CARD_BG)
        .stroke(egui::Stroke::new(1.0f32, BORDER))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(20, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn card_title(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(15.0).strong().color(TEXT));
    ui.add_space(10.0);
}

fn field_text(text: &str) -> egui::RichText {
    egui::RichText::new(text).size(12.5).strong().color(TEXT_WEAK)
}

fn field(ui: &mut egui::Ui, label: &str, hint_text: &str) {
    ui.label(field_text(label));
    if !hint_text.is_empty() {
        ui.label(egui::RichText::new(hint_text).size(11.5).color(TEXT_WEAK));
    }
    ui.add_space(2.0);
}

/// 一行「路径输入框 + 浏览…」，返回是否点了浏览。
fn path_row(ui: &mut egui::Ui, value: &mut String) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 104.0).max(160.0);
        ui.add_sized(
            [w, 32.0],
            egui::TextEdit::singleline(value).margin(egui::Margin::symmetric(8, 6)),
        );
        clicked = secondary_sized(ui, "浏览…", egui::vec2(92.0, 32.0)).clicked();
    });
    clicked
}

fn primary(ui: &mut egui::Ui, enabled: bool, text: &str) -> egui::Response {
    let fill = if enabled {
        ACCENT
    } else {
        Color32Mix::mix(CARD_BG, ACCENT, 0.35)
    };
    let btn = egui::Button::new(egui::RichText::new(text).size(14.0).color(egui::Color32::WHITE))
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .corner_radius(6)
        .min_size(egui::vec2(112.0, 34.0));
    let resp = ui.add_enabled(enabled, btn);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

fn secondary(ui: &mut egui::Ui, text: &str) -> egui::Response {
    secondary_sized(ui, text, egui::vec2(0.0, 34.0)).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn secondary_sized(ui: &mut egui::Ui, text: &str, size: egui::Vec2) -> egui::Response {
    let w = if size.x > 0.0 {
        size.x
    } else {
        ui.fonts(|f| {
            f.layout_no_wrap(
                text.to_string(),
                egui::FontId::proportional(14.0),
                TEXT,
            )
            .size()
            .x
        }) + 28.0
    };
    let btn = egui::Button::new(egui::RichText::new(text).size(14.0).color(TEXT))
        .fill(CARD_BG)
        .stroke(egui::Stroke::new(1.0f32, egui::Color32::from_rgb(0xD2, 0xD2, 0xD2)))
        .corner_radius(6)
        .min_size(egui::vec2(w, size.y));
    ui.add(btn)
}

fn link_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(12.5).color(ACCENT_DARK))
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::NONE)
            .corner_radius(4),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 胶囊标签。
fn badge(ui: &mut egui::Ui, text: &str, fg: egui::Color32, bg: egui::Color32) {
    egui::Frame::default()
        .fill(bg)
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(12.0).color(fg));
        });
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.0).color(TEXT_WEAK));
}

fn banner(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::default()
        .fill(bg)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(text).size(12.5).color(fg));
        });
}

/// 「安装目标」块：把当前要装的 VHD 文件、落到的盘符、卷容量摊开显示。
///
/// 2026-12-17 14:17 现场：文件位置是 12 GB 的 `E:\vhd\win10ltsb.vhdx`，盘符那格还是上次建
/// 10 GB 盘时用的 `W:`，于是照旧往 10 GB 那个盘里装，四次只报“W: 只剩 9.96 GB”。
/// 这块就是让「装到哪」在点开始之前就摆在眼前：文件、盘符、卷总容量、VHD 虚拟大小四个数
/// 一对，挂错盘会直接变红。
fn install_target_block(ui: &mut egui::Ui, vhd_path: &str, letter_text: &str) {
    let vhd = vhd_path.trim();
    let letter = letter_text.trim().chars().next();
    let path_buf = std::path::Path::new(vhd);
    let file_ok = !vhd.is_empty() && path_buf.is_file();
    let vhd_size = if file_ok {
        core::vhd_info(path_buf).ok().map(|i| i.size)
    } else {
        None
    };
    let vol = letter.and_then(|l| core::win::volume_info(&format!("{l}:\\")));
    let gb = |b: u64| b as f64 / 1024f64.powi(3);

    egui::Frame::default()
        .fill(ACCENT_SOFT)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new("安装目标")
                    .size(12.0)
                    .strong()
                    .color(TEXT_WEAK),
            );
            ui.add_space(2.0);
            let file_line = if vhd.is_empty() {
                "（还没填 VHD 路径）".to_string()
            } else if !file_ok {
                format!("{vhd}（文件还不存在，先在上面「创建磁盘」）")
            } else {
                format!(
                    "{vhd}（{}）",
                    match vhd_size {
                        Some(s) => format!("虚拟大小 {:.2} GB", gb(s)),
                        None => "读不出磁头信息，可能不是 VHD/VHDX 文件".to_string(),
                    }
                )
            };
            ui.add(
                egui::Label::new(egui::RichText::new(file_line).size(12.5).color(TEXT))
                    .selectable(true),
            );
            ui.add_space(2.0);
            let (vol_line, vol_color) = match (letter, &vol) {
                (None, _) => ("盘符：还没填".to_string(), WARN_FG),
                (Some(l), None) => (
                    format!("{l}:：还没挂载（点开始安装会自动挂上）"),
                    WARN_FG,
                ),
                (Some(l), Some(v)) => (
                    format!(
                        "{l}:：可用 {:.2} GB / 共 {:.2} GB（{}）",
                        gb(v.free_bytes),
                        gb(v.total_bytes),
                        if v.fs_name.is_empty() {
                            "未格式化"
                        } else {
                            v.fs_name.as_str()
                        }
                    ),
                    TEXT_WEAK,
                ),
            };
            ui.add(
                egui::Label::new(egui::RichText::new(vol_line).size(12.5).color(vol_color))
                    .selectable(true),
            );

            // 结论行：文件不存在 > 错盘 > 装不下 > 余量紧 > 就绪
            let verdict: (String, egui::Color32, egui::Color32) = match (letter, &vol) {
                _ if !vhd.is_empty() && !file_ok => (
                    format!(
                        "这个文件还不存在：先在「创建磁盘」里建出 {vhd}，或把「文件位置」改成已有的 VHD。"
                    ),
                    WARN_BG,
                    WARN_FG,
                ),
                (None, _) => (
                    "先填一个盘符（装完要用它挂载）。".to_string(),
                    WARN_BG,
                    WARN_FG,
                ),
                (Some(l), None) => (
                    format!("{l}: 上还没有卷：如果这个 VHD 是刚建的，点开始安装会自动挂载并复用。"),
                    WARN_BG,
                    WARN_FG,
                ),
                (Some(l), Some(v)) => {
                    if vhd_size.is_some_and(|s| bcd::volume_too_small(v.total_bytes, s)) {
                        (
                            format!(
                                "{l}: 上的卷只有 {:.2} GB，比这个 VHD 小得多 —— 挂的不是这个文件，\
                                 多半是上一个盘还占着 {l}:。换一个盘符再装。",
                                gb(v.total_bytes)
                            ),
                            BAD_BG,
                            BAD_FG,
                        )
                    } else if v.free_bytes / (1024 * 1024) < bcd::MIN_FREE_MB {
                        (
                            format!(
                                "可用只剩 {:.2} GB，装不下 Windows（至少要 10 GB，建议 25 GB）。",
                                gb(v.free_bytes)
                            ),
                            BAD_BG,
                            BAD_FG,
                        )
                    } else if v.free_bytes / (1024 * 1024) < bcd::RECOMMEND_FREE_MB {
                        (
                            format!(
                                "能装，但只剩 {:.2} GB 余量很紧，装系统更新容易失败，建议建到 25 GB 以上。",
                                gb(v.free_bytes)
                            ),
                            WARN_BG,
                            WARN_FG,
                        )
                    } else {
                        (
                            "目标就绪：会装到这个卷，装完在启动菜单里加一条指向该文件的启动项。"
                                .to_string(),
                            egui::Color32::from_rgb(0xE6, 0xF4, 0xEA),
                            OK_GREEN,
                        )
                    }
                }
            };
            ui.add_space(4.0);
            banner(ui, &verdict.0, verdict.1, verdict.2);
        });
}

/// 左侧导航项：选中时淡蓝底 + 左侧强调色竖条。
fn nav_item(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 38.0),
        egui::Sense::click(),
    );
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 8, ACCENT_SOFT);
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 3.0, rect.center().y - 9.0),
            egui::vec2(3.0, 18.0),
        );
        painter.rect_filled(bar, 2, ACCENT);
    } else if resp.hovered() {
        painter.rect_filled(rect, 8, egui::Color32::from_rgb(0xF2, 0xF2, 0xF2));
    }
    painter.text(
        egui::pos2(rect.left() + 16.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.5),
        if selected { ACCENT_DARK } else { TEXT },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Win11 风格的开关。
fn switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let (rect, mut resp) =
        ui.allocate_exact_size(egui::vec2(40.0, 22.0), egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.12);
    let painter = ui.painter();
    let off = egui::Color32::from_rgb(0xC6, 0xC6, 0xC6);
    painter.rect_filled(rect, 11, Color32Mix::mix(off, ACCENT, t));
    let cx = rect.left() + 11.0 + t * (rect.width() - 22.0);
    painter.circle_filled(
        egui::pos2(cx, rect.center().y),
        8.0,
        egui::Color32::WHITE,
    );
    resp
}

fn switch_row(ui: &mut egui::Ui, on: &mut bool, label: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let r = switch(ui, on).on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.add_space(2.0);
        ui.label(egui::RichText::new(label).size(13.5).color(TEXT));
        r
    })
    .inner
}

/// 分段控件（BCD 编辑 / UEFI 启动序列的切换）。
fn seg_button(ui: &mut egui::Ui, selected: bool, text: &str) -> egui::Response {
    let color = if selected { ACCENT_DARK } else { TEXT_WEAK };
    let btn = egui::Button::new(egui::RichText::new(text).size(13.5).color(color))
        .fill(if selected {
            ACCENT_SOFT
        } else {
            egui::Color32::TRANSPARENT
        })
        .stroke(if selected {
            egui::Stroke::new(1.0f32, ACCENT.gamma_multiply(0.45))
        } else {
            egui::Stroke::NONE
        })
        .corner_radius(15)
        .min_size(egui::vec2(0.0, 30.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 列表里一行的显示数据。字段多到用元组读不懂了（0.6.51 加“系统对象”后 clippy 直接报 complex type）。
pub(crate) struct RowView<'a> {
    pub selected: bool,
    pub title: &'a str,
    pub sub: &'a str,
    pub is_vhd: bool,
    pub is_default: bool,
    pub is_dup: bool,
    /// Windows 自带对象（0.6.51）：右侧标「系统」，副行已写明身份
    pub is_system: bool,
}

/// 列表里的一行条目：标题 + 副标题（GUID 或设备路径）+ 右侧标记。
fn entry_row(ui: &mut egui::Ui, v: RowView<'_>) -> egui::Response {
    let RowView {
        selected,
        title,
        sub,
        is_vhd,
        is_default,
        is_dup,
        is_system,
    } = v;
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 48.0), egui::Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 7, ACCENT_SOFT);
    } else if resp.hovered() {
        painter.rect_filled(rect, 7, egui::Color32::from_rgb(0xF5, 0xF5, 0xF5));
    }

    let mut short = title.to_string();
    if short.chars().count() > 20 {
        short = short.chars().take(19).collect::<String>() + "…";
    }
    let text_color = if selected { ACCENT_DARK } else { TEXT };
    painter.text(
        egui::pos2(rect.left() + 12.0, rect.top() + 16.0),
        egui::Align2::LEFT_CENTER,
        short,
        egui::FontId::proportional(13.5),
        text_color,
    );
    let mut sub_short = sub.to_string();
    if sub_short.chars().count() > 30 {
        sub_short = sub_short.chars().take(29).collect::<String>() + "…";
    }
    painter.text(
        egui::pos2(rect.left() + 12.0, rect.top() + 33.0),
        egui::Align2::LEFT_CENTER,
        sub_short,
        egui::FontId::monospace(10.5),
        if is_dup { WARN_FG } else { TEXT_WEAK },
    );

    let mut x = rect.right() - 12.0;
    if is_dup {
        painter.text(
            egui::pos2(x, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "重复",
            egui::FontId::proportional(10.5),
            egui::Color32::from_rgb(0xA4, 0x2B, 0x2B),
        );
        x -= 34.0;
    }
    if is_default {
        painter.text(
            egui::pos2(x, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "默认",
            egui::FontId::proportional(10.5),
            OK_GREEN,
        );
        x -= 30.0;
    }
    if is_vhd {
        painter.text(
            egui::pos2(x, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "VHD",
            egui::FontId::proportional(10.5),
            ACCENT,
        );
        x -= 34.0;
    }
    // 0.6.51：Windows 自带对象标「系统」，和真正的启动项一眼分开（灰色，不抢眼）
    if is_system {
        painter.text(
            egui::pos2(x, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "系统",
            egui::FontId::proportional(10.5),
            TEXT_WEAK,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 小号次级按钮，用于列表下方的一排操作。
fn small_btn(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(text).size(12.5).color(TEXT))
        .fill(CARD_BG)
        .stroke(egui::Stroke::new(
            1.0f32,
            egui::Color32::from_rgb(0xD6, 0xD6, 0xD6),
        ))
        .corner_radius(6)
        .min_size(egui::vec2(0.0, 28.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 从固件/BCD 设备字符串里取出“真正有信息的那一段”：
/// `partition=\Device\HarddiskVolume2\EFI\Microsoft\Boot\bootmgfw.efi` -> `\EFI\...`；
/// `vhd=[C:]\vhd\sys1.vhdx` -> `\vhd\sys1.vhdx`。
fn device_tail(device: &str) -> String {
    let d = device.trim();
    let lower = d.to_ascii_lowercase();
    if let Some(i) = lower.find("\\efi\\") {
        return d[i..].to_string();
    }
    if let Some(i) = d.find(']') {
        if i + 1 < d.len() {
            return d[i + 1..].to_string();
        }
    }
    d.to_string()
}

/// 从标题文字里读出它“自称”是哪一代 Windows。读不出返回 None。
fn title_family(title: &str) -> Option<&'static str> {
    let t = title.to_ascii_lowercase();
    if t.contains("windows 11") || t.contains("win11") {
        Some("Windows 11")
    } else if t.contains("windows 10") || t.contains("win10") {
        Some("Windows 10")
    } else {
        None
    }
}

/// 把标题里的版本词换成实测值，其余原样保留。
fn retitle(title: &str, actual: &str) -> String {
    let t = title.to_ascii_lowercase();
    for (pat, len) in [("windows 11", 10usize), ("windows 10", 10), ("win11", 5), ("win10", 5)] {
        if let Some(i) = t.find(pat) {
            let mut out = String::new();
            out.push_str(title.get(..i).unwrap_or(""));
            out.push_str(actual);
            out.push_str(title.get(i + len..).unwrap_or(""));
            return out;
        }
    }
    format!("{title}（{actual}）")
}

fn log_color(line: &str) -> egui::Color32 {
    if line.starts_with("[失败]") {
        egui::Color32::from_rgb(0xF4, 0x87, 0x71)
    } else if line.starts_with("[完成]") {
        egui::Color32::from_rgb(0x89, 0xD1, 0x85)
    } else if line.starts_with("[开始]") {
        egui::Color32::from_rgb(0x56, 0x9C, 0xD6)
    } else {
        egui::Color32::from_rgb(0xD4, 0xD4, 0xD4)
    }
}

/// egui 自带字体没有中文，这里挂载系统的微软雅黑。
///
/// 为了让二进制不带内置字体（省 1.4 MB），这里必须自己找字体：先按常用中文字体顺序试，
/// 再退化到扫描 %WINDIR%\Fonts 里任意能读到的字体。一个都找不到时界面会是空白，所以
/// 失败要写进日志，方便定位是不是在阉割过的 WinPE 里跑。
/// 只认 TTF/OTF/TTC 的文件头，别把截断文件或伪字体喂给 egui。
fn looks_like_font(path: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    matches!(
        &head,
        [0x00, 0x01, 0x00, 0x00] | b"true" | b"typ1" | b"OTTO" | b"ttcf"
    )
}
fn install_cjk_font(ctx: &egui::Context) {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let fonts_dir = std::path::Path::new(&windir).join("Fonts");
    for name in [
        // 覆盖优先：雅黑、宋体、黑体三个先来，常用汉字基本齐全
        "msyh.ttc",
        "msyh.ttf",
        "simsun.ttc",
        "simhei.ttf",
        // 再往下是生僻字（Ext-B）和风格变体，默认不加载
        "simsunb.ttf",
        "simkai.ttf",
        "msjh.ttc",
        "Deng.ttf",
        "simyou.ttf",
        "simfang.ttf",
        "arialuni.ttf",
        "msyhl.ttc",
    ] {
        candidates.push(fonts_dir.join(name));
    }
    // 兜底：扫一遍字体目录，按扩展名挑，顺序无所谓，能显示中文就行
    if let Ok(rd) = std::fs::read_dir(&fonts_dir) {
        let mut extra: Vec<std::path::PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                matches!(
                    p.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
                    Some("ttc" | "ttf" | "otf")
                )
            })
            .collect();
        extra.sort();
        candidates.extend(extra);
    }

    // 读字体组成回退链：某个字体缺字时 egui 会自动用下一个补。
    // 默认只挂 2 个（雅黑 + 宋体，共 38MB）：雅黑当主力，宋体补它缺的字，
    // 这一对已经覆盖 GB18030 常用字；6 个的完整链要多占 150MB 工作集，
    // 换来的只是 Ext-B 生僻字和楷体/细雅黑这些风格变体。
    // 真遇上生僻字要显示，用 VHD1K_FONTS=6（或 all）回到完整回退链。
    let want = std::env::var("VHD1K_FONTS").ok();
    let (max_n, max_bytes) = match want.as_deref() {
        Some("all") => (8usize, 120 * 1024 * 1024),
        Some(v) => (
            v.trim().parse::<usize>().unwrap_or(2).clamp(1, 8),
            120 * 1024 * 1024,
        ),
        None => (2usize, 40 * 1024 * 1024),
    };
    let mut loaded: Vec<(std::path::PathBuf, Vec<u8>)> = Vec::new();
    let mut total = 0usize;
    for path in candidates {
        if loaded.len() >= max_n {
            break;
        }
        let Ok(len) = std::fs::metadata(&path).map(|m| m.len() as usize) else {
            continue;
        };
        if len == 0 || len > 30 * 1024 * 1024 || total + len > max_bytes {
            continue;
        }
        // 先认字体魔数：精简 PE 里偶尔有被截断/改了扩展名的文件，
        // 直接喂给 egui 会在字形栅格化时 panic，整个界面就没了。
        if !looks_like_font(&path) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            total += len;
            loaded.push((path, bytes));
        }
    }
    if loaded.is_empty() {
        crate::log_line("[警告] 没能从系统里找到可用字体，界面文字可能显示为空白（本版不再内置字体）");
        return;
    }

    // 每个字体单独注册一个 probeN family，方便事后逐个查缺字
    let mut fonts = egui::FontDefinitions::default();
    let mut keys: Vec<String> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    for (i, (path, bytes)) in loaded.into_iter().enumerate() {
        let key = format!("cjk{i}");
        fonts
            .font_data
            .insert(key.clone(), egui::FontData::from_owned(bytes).into());
        let probe: std::sync::Arc<str> = format!("probe{i}").into();
        fonts
            .families
            .insert(egui::FontFamily::Name(probe), vec![key.clone()]);
        paths.push(path.display().to_string());
        keys.push(key);
    }
    for (i, key) in keys.iter().enumerate() {
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(i, key.clone());
        }
    }
    ctx.set_fonts(fonts);

    if let Ok(mut g) = FONT_PATHS.lock() {
        *g = paths.clone();
    }
    crate::log_line(&format!(
        "界面字体：{}（共 {} 个，{}，占 {}MB）",
        paths.join("、"),
        paths.len(),
        if want.is_none() {
            "缺字回退链就绪；要生僻字请设 VHD1K_FONTS=6 再启动"
        } else {
            "按 VHD1K_FONTS 指定加载"
        },
        total / (1024 * 1024)
    ));
}

/// 已注册的字体文件，供启动后做缺字自检。
static FONT_PATHS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static FONT_CHECKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 界面上每天都在用的字，缺一个用户就会看到 ? 或方块。
const NEED_CHARS: &str = "一键安装磁盘引导修复挂载合并差分创建启动管理关于日志版本作者说明文件\
大小成功失败错误检查请选择确定取消写入读取删除添加保存退出重新扫描容量盘符卷标映像源系统\
正在读取否是否已未的在了和与或请不要可以必须首先然后点击按钮输入路径备份还原";

/// 缺字自检。必须放在 `Context::run()` 开始之后调用——
/// egui 在第一次 run 之前没有字体表，`ctx.fonts()` 会直接 panic。
fn font_selfcheck(ctx: &egui::Context) {
    if FONT_CHECKED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let paths = FONT_PATHS.lock().map(|g| g.clone()).unwrap_or_default();
    if paths.is_empty() {
        return;
    }
    let fid = egui::FontId::proportional(14.0);
    let missing: String = NEED_CHARS
        .chars()
        .filter(|c| !ctx.fonts(|f| f.has_glyph(&fid, *c)))
        .collect();
    if missing.is_empty() {
        crate::log_line("[字体] 自检通过：常用汉字全部有字形");
        return;
    }
    crate::log_line(&format!(
        "[警告] 界面字体缺字：{missing} —— 这些字会显示成 ? 或方块，以下逐个字体诊断："
    ));
    for (i, p) in paths.iter().enumerate() {
        let probe: std::sync::Arc<str> = format!("probe{i}").into();
        let pf = egui::FontId::new(14.0, egui::FontFamily::Name(probe));
        let miss: String = NEED_CHARS
            .chars()
            .filter(|c| !ctx.fonts(|f| f.has_glyph(&pf, *c)))
            .collect();
        if miss.is_empty() {
            crate::log_line(&format!("  字体{i} {p}：齐全"));
        } else {
            crate::log_line(&format!("  字体{i} {p}：缺 {miss}"));
        }
    }
}

/// 界面顶部的临时提示条：文本 + 写入时刻。
static FLASH: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

const FLASH_SECS: u64 = 10;

/// 显示一条顶部提示（10 秒后自动消失，可点「知道了」提前关掉）。
fn set_flash(msg: &str) {
    if let Ok(mut g) = FLASH.lock() {
        *g = Some((msg.to_string(), std::time::Instant::now()));
    }
}

/// 取当前该显示的提示；过期的顺手清掉。
fn current_flash() -> Option<String> {
    let mut g = FLASH.lock().ok()?;
    match g.as_ref() {
        Some((text, at)) if at.elapsed().as_secs() < FLASH_SECS => Some(text.clone()),
        Some(_) => {
            *g = None;
            None
        }
        None => None,
    }
}

fn clear_flash() {
    if let Ok(mut g) = FLASH.lock() {
        *g = None;
    }
}


/// 统一包一层：PE 里直接不弹（没有资源管理器，弹了也可能崩），
/// 其余环境用 catch_unwind 兜住 rfd 的 panic，失败一律退回“手填路径”。
/// 文件对话框这一次的结论。
enum Pick {
    Got(String),
    Cancelled,
    /// 系统对话框根本没打开（精简 PE 缺 shell 组件），交给内置浏览器。
    Unavailable,
}

/// 内置浏览器要回填到哪个字段。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathWant {
    Create,
    DiffParent,
    MergeChild,
    Mount,
    InstSrc,
}

/// 调系统文件对话框。
///
/// WinPE 也照常弹：PE 只要带 shell 组件（能显示桌面图标的那种）就能用 IFileOpenDialog，
/// 和正常系统一样浏览文件。真遇到精简到没有 shell 的 PE，对话框会「瞬间返回空」——
/// 这种情况按 `Unavailable` 处理，由调用方改用内置文件浏览器，不要求用户手输路径。
fn ask_path(f: impl FnOnce() -> Option<String>) -> Pick {
    // 自测/兜底开关：VHD1K_BUILTIN_BROWSER=1 时跳过系统对话框，直接用内置浏览器。
    if std::env::var("VHD1K_BUILTIN_BROWSER").is_ok_and(|v| v != "0") {
        log_line("[浏览] 按 VHD1K_BUILTIN_BROWSER 设置改用内置文件浏览器");
        return Pick::Unavailable;
    }
    let t0 = std::time::Instant::now();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Some(p)) => Pick::Got(p),
        Ok(None) => {
            // 人点「取消」至少要看一眼对话框，通常几百毫秒起步；
            // 几十毫秒就返回空，基本是对话框压根没起来。
            if t0.elapsed().as_millis() < 400 {
                log_line("[浏览] 系统文件对话框没能打开（此环境可能缺 shell/COM），改用内置文件浏览器");
                Pick::Unavailable
            } else {
                log_line("[浏览] 没有选中文件");
                Pick::Cancelled
            }
        }
        Err(_) => {
            log_line("[浏览] 文件对话框异常（此环境可能缺 shell/COM），改用内置文件浏览器");
            Pick::Unavailable
        }
    }
}

/// 选择已存在的虚拟磁盘文件。
fn pick_existing() -> Pick {
    ask_path(|| {
        rfd::FileDialog::new()
            .set_title("选择虚拟磁盘")
            .add_filter("虚拟磁盘", &["vhdx", "vhd"])
            .add_filter("全部文件", &["*"])
            .pick_file()
            .map(|p| p.display().to_string())
    })
}

/// 选择安装源：Windows ISO，或已解压出来的 install.wim / install.esd。
fn pick_install_source() -> Pick {
    ask_path(|| {
        rfd::FileDialog::new()
            .set_title("选择 Windows 安装源")
            .add_filter("Windows 安装源", &["iso", "wim", "esd"])
            .add_filter("光盘映像", &["iso"])
            .add_filter("映像文件", &["wim", "esd"])
            .pick_file()
            .map(|p| p.display().to_string())
    })
}

/// 选择“要新建”的虚拟磁盘路径（保存对话框）。
fn pick_new(default_name: &str) -> Pick {
    ask_path(|| {
        rfd::FileDialog::new()
            .set_title("虚拟磁盘保存位置")
            .add_filter("VHDX", &["vhdx"])
            .add_filter("VHD", &["vhd"])
            .set_file_name(default_name)
            .save_file()
            .map(|p| p.display().to_string())
    })
}
/// 日志落盘位置：优先程序同目录，其次 %TEMP%、%USERPROFILE%、当前目录、X:\ 根。
/// GUI 子系统没有控制台，panic 和启动错误不落盘的话，用户只能看到“双击没反应”。
///
/// 为什么不能只用 %TEMP%：精简 PE 的 GetTempPath 往往返回
/// `X:\Users\Default\AppData\Local\Temp\`，而那个目录在 PE 里根本不存在，
/// `create(true)` 不会自动建父目录，于是日志静默写不出去（0.6.7 及更早就是这样）。
fn log_path_pick() -> PathBuf {
    let mut dirs: Vec<PathBuf> = Vec::new();
    // 1) 程序所在目录：看得最方便，PE 里一般是 U 盘/本地盘上的解压目录
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_path_buf());
        }
    }
    // 2) %TEMP%：目录不存在就先试着建，建不出来跳过
    let tmp = std::env::temp_dir();
    if !tmp.exists() {
        let _ = std::fs::create_dir_all(&tmp);
    }
    if tmp.exists() {
        dirs.push(tmp.clone());
    }
    // 3) %USERPROFILE%
    if let Ok(u) = std::env::var("USERPROFILE") {
        let d = PathBuf::from(u);
        if d.exists() {
            dirs.push(d);
        }
    }
    // 4) 当前目录
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    // 5) PE 兜底：X: 盘根（RAM 盘可写，实在不行就是它）
    dirs.push(PathBuf::from("X:\\"));

    for d in dirs {
        let p = d.join(LOG_NAME);
        let ok = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .is_ok();
        if ok {
            return p;
        }
    }
    std::env::temp_dir().join(LOG_NAME)
}

/// 两份日志就用中文名，放在程序目录里：Explorer 默认不显示扩展名，
/// 叫 vhd1k-gui.log 的话会显示成和 exe 同名的「vhd1k-gui 文本文档」，用户根本认不出来
/// ——0.6.16 就有用户反馈“日志没存到工具文件夹里”，其实一直在，只是看不出来。
const LOG_NAME: &str = "操作日志.log";
const ERR_NAME: &str = "错误日志.log";

/// 进程内只探测一次：路径结果缓存，避免每写一行都试一遍。
fn log_path() -> PathBuf {
    static LOG_FILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    LOG_FILE.get_or_init(log_path_pick).clone()
}

/// 供界面显示：日志的实际落盘位置（和 %TEMP% 不一样时用户容易找错地方）。
fn log_display() -> String {
    log_path().display().to_string()
}

/// 打开日志文件：先找 notepad，再退回 cmd start（用系统关联打开）。
/// 两个都不行就把路径返回给调用方，由界面提示用户手动去看。
fn open_log() -> Result<(), String> {
    let p = log_path();
    if !p.exists() {
        log_line("---- 日志文件由「打开日志」创建 ----");
    }
    open_file(&p)
}

/// 错误日志：和主日志同目录，只攒报错（[失败] / [警告] / [error] / panic / 未生效），
/// 每条带上“当时在做什么”和出错前几行，方便用户直接把这份文件发出来。
fn err_path() -> PathBuf {
    static ERR_FILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ERR_FILE
        .get_or_init(|| log_path().with_file_name(ERR_NAME))
        .clone()
}

/// 日志所在目录（PE 里可能退到 %TEMP% 或 X:\，界面要能显示/打开真实位置）。
fn log_dir_display() -> String {
    log_path()
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// 打开日志所在文件夹（资源管理器）。PE 里没有 explorer 就退到 cmd start。
fn open_log_dir() -> Result<(), String> {
    let dir = log_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let s = dir.display().to_string();
    if std::process::Command::new("explorer").arg(&s).spawn().is_ok() {
        return Ok(());
    }
    if std::process::Command::new("cmd")
        .args(["/c", "start", "", &s])
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    Err(s)
}

fn err_display() -> String {
    err_path().display().to_string()
}

fn err_exists() -> bool {
    err_path().is_file()
}

fn open_err() -> Result<(), String> {
    let p = err_path();
    if !p.is_file() {
        return Err(p.display().to_string());
    }
    open_file(&p)
}

fn open_file(p: &std::path::Path) -> Result<(), String> {
    let s = p.display().to_string();
    if std::process::Command::new("notepad").arg(&s).spawn().is_ok() {
        return Ok(());
    }
    if std::process::Command::new("cmd")
        .args(["/c", "start", "", &s])
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    Err(s)
}

/// 这一行算不算“报错”。日志前缀是统一约定的，按前缀筛比满屏找关键词可靠；
/// 「未生效」来自 BCD 改动失败那句（[变化] … 未生效：原因），也一起收进来。
/// 错误日志里的分级。0.6.35 虚拟机 PE 现场：一次**成功**的修复引导（bcdboot 成功、
/// 系统也确实起来了）只因为末尾一句 `[警告] 未指定目标分区…` 就把整段塞进了
/// “错误日志.log”，文件头却写着“只记报错”——用户打开只看到一条警告，以为工具坏了。
/// 警告归警告块，只有失败类才算报错。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ErrLevel {
    Warn,
    Fail,
}

/// 这一行要不要进错误日志、按哪个级别记。`None` 表示只留在操作日志里。
fn err_level(s: &str) -> Option<ErrLevel> {
    let t = s.trim_start();
    const FAIL: [&str; 5] = ["[失败]", "[错误]", "[error]", "[panic]", "[致命]"];
    if FAIL.iter().any(|p| t.starts_with(p)) || t.contains("未生效") {
        return Some(ErrLevel::Fail);
    }
    if t.starts_with("[警告]") {
        return Some(ErrLevel::Warn);
    }
    None
}

fn is_error_line(s: &str) -> bool {
    err_level(s).is_some()
}

/// 错误日志的开头说明：版本 + 操作日志在哪，用户发文件过来时一眼能对上是哪个版本。
fn err_header_text() -> String {
    format!(
        "---- vhd1k-gui {} 错误日志（只记报错与警告，照这份就能复现问题）----\n操作日志：{}",
        env!("CARGO_PKG_VERSION"),
        log_display()
    )
}

/// 把一条报错连同上下文写进错误日志。
fn err_record(context: &[String], line: &str) {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| append_utf16(&err_path(), &err_header_text()));
    let mut out = String::new();
    let tag = match err_level(line) {
        Some(ErrLevel::Fail) => "报错",
        Some(ErrLevel::Warn) => "警告",
        None => "报错",
    };
    out.push_str(&format!("==== {tag} {} ====\n", stamp()));
    // 最近一次 [开始] 那行就是“当时在做什么”，单独拎出来放最前面
    if let Some(start) = context.iter().rev().find(|l| l.trim_start().starts_with("[开始]")) {
        out.push_str(&format!("{}\n", start.trim()));
    }
    let tail: Vec<&String> = context
        .iter()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if !tail.is_empty() {
        out.push_str("[上下文]\n");
        for l in tail {
            out.push_str(&format!("  {}\n", l.trim()));
        }
    }
    out.push_str(&format!("{}\n\n", line.trim()));
    append_utf16(&err_path(), out.trim_end_matches('\n'));
}

/// 本地时间，形如 `2026-12-16 18:30:12`。
/// 不为一行时间戳引 chrono：GetLocalTime 是 kernel32 现成的，PE 里也一定有。
fn stamp() -> String {
    #[repr(C)]
    struct SystemTime {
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
        fn GetLocalTime(st: *mut SystemTime);
    }
    let mut st = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.year, st.month, st.day, st.hour, st.minute, st.second
    )
}

/// 日志按 UTF-16LE + BOM 写：cmd 里 `type`、记事本、PowerShell 都能直接读，
/// 不会出现“UTF-8 中文在 GBK 控制台里变成乱码”的问题。
///
/// 要不要写 BOM 只能看「文件是不是空的」：log_path_pick() 试开时已经把文件建出来
/// （0 字节），按「文件是否存在」判断会永远跳过 BOM；没有 BOM 的 UTF-16LE 文件
/// 记事本会按 ANSI 打开，整篇变成乱码、行尾还被认成 Macintosh(CR)。
///
/// 每条前面加时间戳、多行消息逐行加：这份文件是给用户当“做了哪些操作、有什么变化”
/// 的记录看的，没有时间就分不清哪一段是同一轮操作。
fn log_line(msg: &str) {
    log_line_ctx(msg, None);
}

/// 写操作日志；这一行要是报错，顺手也记进错误日志。
/// `ctx` 是“出错前面板里那几行”，只有界面调用时给（能看出当时在做什么、上一条命令是什么）；
/// 启动阶段的字体/渲染/panic 没有上下文，给 None。
fn log_line_ctx(msg: &str, ctx: Option<&[String]>) {
    append_utf16(&log_path(), msg);
    if is_error_line(msg) {
        err_record(ctx.unwrap_or(&[]), msg);
    }
}

/// 统一按 UTF-16LE + BOM 追加；空文件才补 BOM（见 log_line 上面的说明）。
///
/// 换行：内核输出（diskpart 的进度行）会带裸 `\r`，`str::lines()` 只在 `\n` 上切、
/// 只去掉紧贴 `\n` 的那个 `\r`，剩下的裸 CR 会被原样写进 UTF-16 文本，记事本打开就弹
/// “换行符不一致”（0.6.16 实测反馈）。这里先把 `\r\n` / `\r` 全部规整成 `\n` 再逐行写，
/// 文件里只可能出现 CRLF。
fn append_utf16(path: &std::path::Path, msg: &str) {
    use std::io::Write;
    let empty = std::fs::metadata(path).map(|m| m.len() == 0).unwrap_or(true);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        if empty {
            let _ = f.write_all(&[0xFF, 0xFE]);
        }
        let ts = stamp();
        // 顺序不能反：先把 CRLF 折成 LF，再单独处理剩下的裸 CR
        let norm = msg.replace("\r\n", "\n").replace('\r', "\n");
        let mut buf: Vec<u8> = Vec::with_capacity(msg.len() * 2 + 48);
        for line in norm.lines() {
            let text = if line.trim().is_empty() {
                String::new()
            } else {
                format!("[{ts}] {line}")
            };
            for u in text.encode_utf16() {
                buf.extend_from_slice(&u.to_le_bytes());
            }
            buf.extend_from_slice(&[b'\r', 0, b'\n', 0]);
        }
        if msg.is_empty() {
            buf.extend_from_slice(&[b'\r', 0, b'\n', 0]);
        }
        let _ = f.write_all(&buf);
    }
}

/// 老日志（0.6.16 及更早）里已经混进了裸 CR：启动时一次性规整成 CRLF，免得记事本每次都弹
/// “换行符不一致”还把行切错。只动我们自己写的 UTF-16LE+BOM 文件，其它一律不碰。
fn normalize_log_file(path: &std::path::Path) {
    use std::io::Write;
    let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else {
        return;
    };
    // 太大就别在 PE 里折腾了（正常一份日志几百 KB）；小于 2 字节也没有 BOM 可谈
    if !(2..=64 * 1024 * 1024).contains(&len) {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    if !bytes.starts_with(&[0xFF, 0xFE]) || (bytes.len() - 2) % 2 != 0 {
        return;
    }
    let units: Vec<u16> = bytes[2..]
        .chunks(2)
        .filter(|c| c.len() == 2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let text = String::from_utf16_lossy(&units);
    // 裸 CR 的判定：前面不是 CR、后面不是 LF
    let chars: Vec<char> = text.chars().collect();
    let lone = chars.iter().enumerate().any(|(i, c)| {
        *c == '\r'
            && !(i > 0 && chars[i - 1] == '\r')
            && chars.get(i + 1) != Some(&'\n')
    });
    if !lone {
        return;
    }
    let fixed = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    let mut out: Vec<u8> = Vec::with_capacity(fixed.len() * 2 + 2);
    out.extend_from_slice(&[0xFF, 0xFE]);
    for u in fixed.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        let _ = f.write_all(&out);
    }
}

/// 启动失败时弹窗告知，避免“双击没反应”这种无从排查的表现。
fn show_error_box(title: &str, text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let c: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x10);
    }
}

/// 是 / 否 询问框，返回 true 表示点了“是”。
fn ask_yes_no(title: &str, text: &str) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let c: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    // 0x04 = MB_YESNO，0x20 = MB_ICONQUESTION
    let r = unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x04 | 0x20) };
    r == 6 // IDYES
}

/// 渲染后端：只用 wgpu（D3D12 / Vulkan / WARP 软件光栅）。
///
/// 以前还编了 glow(OpenGL) 作为降级，靠同目录 20MB 的 Mesa opengl32.dll 在无 3D 的
/// 虚拟机里软件渲染。0.6.2 起改为「wgpu + 自选适配器」：没有硬件适配器时手动挑
/// D3D12 的 WARP 软件光栅，同样能画界面，DLL 彻底不需要。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RenderMode {
    Auto,
    Wgpu,
    /// 仅为兼容旧脚本保留，实际按 wgpu 处理
    Glow,
    /// 纯软件渲染（CPU 画 + GDI 贴图）。没有 D3D12/Vulkan 的 PE 用它。
    Soft,
}

/// 支持 `--renderer=xxx` / `-r xxx` / 环境变量 VHD1K_RENDERER。保留参数是为了旧脚本不报错。
fn pick_render_mode() -> (RenderMode, String) {
    let mut raw = String::new();
    let mut source = "默认";
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(v) = a.strip_prefix("--renderer=") {
            raw = v.to_string();
            source = "命令行";
        } else if a == "--renderer" && i + 1 < args.len() {
            raw = args[i + 1].clone();
            source = "命令行";
            i += 1;
        } else if let Some(v) = a.strip_prefix("-r=") {
            raw = v.to_string();
            source = "命令行";
        } else if a == "-r" && i + 1 < args.len() {
            raw = args[i + 1].clone();
            source = "命令行";
            i += 1;
        }
        i += 1;
    }
    if raw.is_empty() {
        if let Ok(v) = std::env::var("VHD1K_RENDERER") {
            raw = v;
            source = "环境变量";
        }
    }
    let want = raw.trim().to_ascii_lowercase();
    let mode = match want.as_str() {
        "" => RenderMode::Auto,
        "wgpu" | "d3d12" | "vulkan" => RenderMode::Wgpu,
        "soft" | "gdi" | "none" => RenderMode::Soft,
        "glow" | "opengl" | "gl" | "software" | "sw" | "cpu" => {
            log_line("[提示] glow(OpenGL) 后端已移除，software 按纯软件渲染处理");
            RenderMode::Soft
        }
        _ => {
            log_line(&format!("[提示] 看不懂 --renderer={want}，按自动处理"));
            RenderMode::Auto
        }
    };
    (mode, source.to_string())
}

/// 仅供开发自测（debug 构建 + VHD1K_DEMO_BCD）：无管理员权限时无法读 BCD，
/// 用假条目检查列表与右栏详情的排版是否被裁。
#[cfg(debug_assertions)]
fn demo_entries() -> Vec<bcd::EntryDetail> {
    let mk = |kind: &str, id: &str, fields: Vec<(&str, &str)>| bcd::EntryDetail {
        kind: kind.to_string(),
        id: id.to_string(),
        fields: fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    vec![
        mk(
            "Windows 启动管理器",
            "{4934906d-f872-11f1-a08d-00155d09c400}",
            vec![
                ("description", "Windows 11"),
                ("device", "vhd=[C:]\\vhd\\win10.vhdx"),
                ("osdevice", "vhd=[C:]\\vhd\\win10.vhdx"),
                ("path", "\\windows\\system32\\winload.efi"),
                ("locale", "zh-CN"),
                ("inherit", "{01a9c767-11f1-a08d-00155d09c400}"),
                ("displayorder", "{4934906d-f872-11f1-a08d-00155d09c400}"),
                ("timeout", "5"),
                ("bootmenupolicy", "Standard"),
            ],
        ),
        mk(
            "Windows 启动加载器",
            "{01a9c767-11f1-a08d-00155d09c400}",
            vec![
                ("description", "Windows 11"),
                ("device", "partition=C:"),
                ("osdevice", "partition=C:"),
                ("path", "\\windows\\system32\\winload.efi"),
                ("systemroot", "\\windows"),
            ],
        ),
        mk(
            "Windows 启动加载器",
            "{e0173c8b-f883-11f1-a08d-00155d09c400}",
            vec![
                ("description", "Windows [win10_V1.vhdx]"),
                ("device", "vhd=[C:]\\vhd\\win10_v1.vhdx"),
                ("osdevice", "vhd=[C:]\\vhd\\win10_v1.vhdx"),
                ("path", "\\windows\\system32\\winload.efi"),
                ("systemroot", "\\windows"),
            ],
        ),
    ]
}

/// 自己挑 wgpu 适配器。
///
/// 默认的 `request_adapter(force_fallback_adapter=false)` 会**跳过** CPU 类型适配器，
/// 在没有 3D 加速的虚拟机里就只剩 WARP（Microsoft Basic Render Driver），于是报
/// `no suitable adapter found: request_adapters returned None`。
/// 这里改成自己选：先挑能呈现到窗口的硬件适配器，没有就挑软件适配器（WARP），
/// WARP 走 D3D12 软件光栅，照样能画界面 —— 也就不再需要 20MB 的 Mesa opengl32.dll。
fn wgpu_config() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::wgpu;
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};

    let force_warp = std::env::var("VHD1K_FORCE_WARP")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let mut cfg = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(mut c) = cfg.wgpu_setup.clone() {
        // 只用 D3D12 / Vulkan。wgpu 的 GL(gles) 后端是 eframe 顺带编进来的，
        // 它静态依赖 opengl32.dll；把后端限死在这两个，运行时也就永远不会去摸 GL。
        if std::env::var_os("WGPU_BACKEND").is_none() {
            c.instance_descriptor.backends =
                wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
        }
        c.native_adapter_selector = Some(std::sync::Arc::new(
            move |adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>| {
                let usable = |a: &wgpu::Adapter| match surface {
                    Some(s) => a.is_surface_supported(s),
                    None => true,
                };
                for a in adapters {
                    let i = a.get_info();
                    log_line(&format!(
                        "[wgpu] 适配器：{} / {:?} / {:?} / 可呈现={}",
                        i.name,
                        i.backend,
                        i.device_type,
                        usable(a)
                    ));
                }
                let pick = |want_cpu: bool| {
                    adapters.iter().find(|a| {
                        usable(a) && (a.get_info().device_type == wgpu::DeviceType::Cpu) == want_cpu
                    })
                };
                let chosen = if force_warp {
                    pick(true).or_else(|| pick(false))
                } else {
                    pick(false).or_else(|| pick(true))
                };
                match chosen {
                    Some(a) => {
                        log_line(&format!("[wgpu] 选用：{}", a.get_info().name));
                        Ok(a.clone())
                    }
                    None => adapters
                        .first()
                        .cloned()
                        .ok_or_else(|| "没有枚举到任何图形适配器（DX12/Vulkan 都没有）".to_string()),
                }
            },
        ));
        cfg.wgpu_setup = WgpuSetup::CreateNew(c);
    }
    cfg
}

fn main() -> eframe::Result<()> {
    std::panic::set_hook(Box::new(|info| log_line(&format!("[panic] {info}"))));
    // 先把老日志里的裸 CR 规整掉，再往里追加本轮的记录
    normalize_log_file(&log_path());
    normalize_log_file(&err_path());
    log_line("---- 启动 vhd1k-gui ----");
    log_line(&format!("[日志] 落盘位置：{}", log_display()));

    // vhd1k-gui.exe --open-log：不开界面，直接拿记事本打开日志（PE 里手敲命令时省事）
    if std::env::args().any(|a| a == "--open-log") {
        match open_log() {
            Ok(()) => println!("日志已打开：{}", log_display()),
            Err(p) => println!("没能打开记事本，请手动查看：{p}"),
        }
        return Ok(());
    }

    let (mode, source) = pick_render_mode();
    log_line(&format!("渲染模式: {mode:?}（来源：{source}）"));

    // 明确要求软件渲染（PE 里没有图形栈时用）
    if mode == RenderMode::Soft {
        log_line("[渲染] 使用纯软件渲染（GDI），不依赖 D3D/Vulkan/DLL");
        return match soft::run() {
            Ok(()) => Ok(()),
            Err(e) => {
                log_line(&format!("[error] 软件渲染失败：{e}"));
                show_error_box(
                    "VHD(X) Tool",
                    &format!("软件渲染也起不来：{e}\n\n请改用命令行版 vhd1k.exe。"),
                );
                std::process::exit(1);
            }
        };
    }

    // 只编了 wgpu 一条路：D3D12 硬件，或 D3D12 的 WARP 软件光栅（虚拟机无 3D 时）。
    // glow(OpenGL) 后端已不再编译。
    let chain: Vec<(&str, eframe::Renderer)> = {
        if mode == RenderMode::Glow {
            log_line("[提示] 本版没有编译 OpenGL(glow) 后端，按 wgpu 处理");
        }
        vec![(
            "wgpu(D3D12/Vulkan，含 WARP 软件光栅)",
            eframe::Renderer::Wgpu,
        )]
    };

    let mut last_err: Option<String> = None;
    for (name, renderer) in chain {
        log_line(&format!("尝试渲染后端: {name}"));
        let opts = eframe::NativeOptions {
            renderer,
            wgpu_options: wgpu_config(),
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([920.0, 620.0])
                .with_min_inner_size([760.0, 520.0]),
            ..Default::default()
        };
        match eframe::run_native(
            "VHD(X) Tool",
            opts,
            Box::new(|cc| Ok(Box::new(App::new(cc)))),
        ) {
            Ok(()) => {
                log_line(&format!("正常退出（后端 {name}）"));
                return Ok(());
            }
            Err(e) => {
                // PE / 无显卡驱动的机器里 wgpu 起不来是常态，后面会自动退到软件渲染。
                // 这条只写操作日志、记成「提示」：写进错误日志会让人以为工具坏了。
                // 真要排障，照样能从操作日志里看到完整原因。
                log_line(&format!(
                    "[提示] 后端 {name} 起不来：{e}（PE 或没装显卡驱动时属正常，自动改用软件渲染）"
                ));
                last_err = Some(format!("{name}: {e}"));
            }
        }
    }

    let detail = last_err.unwrap_or_else(|| "未知原因".to_string());
    log_line(&format!("[降级] wgpu 起不来（{detail}），改用纯软件渲染…"));
    match soft::run() {
        Ok(()) => {
            log_line("正常退出（软件渲染）");
            return Ok(());
        }
        Err(e) => log_line(&format!("[error] 软件渲染也失败：{e}")),
    }
    // 起不来就把图形环境说清楚：PE 里最容易缺的就是 d3d12/dxgi/WARP 这几件，
    // 光看“没有适配器”不知道是没显卡还是系统缺 DLL。
    let diag = graphics_diag();
    log_line(&diag);
    let msg = format!(
        "界面初始化失败：\n{detail}\n\n日志：{}\n\n{diag}\n\
         说明：本版本用 Direct3D 12 / Vulkan 渲染（没显卡时用系统自带 WARP 软件光栅），\
         不需要 opengl32.dll。\n\
         (1) 虚拟机里请把显示适配器设成 Hyper-V/VMware 的合成显卡（不要用“Microsoft 基本显示适配器”）；\n\
         (2) 精简 PE 若上面列出 d3d12.dll / d3d10warp.dll 缺失，说明它没有图形栈，\
         请改用命令行版 vhd1k.exe（功能相同），例如：\n\
         \x20  vhd1k.exe create D:\\vhd\\win.vhdx --size-gb 40 --letter W\n\
         \x20  vhd1k.exe bcd add D:\\vhd\\win.vhdx --desc \"Windows 11 [VHD]\"\n\
         \x20  vhd1k.exe repair --scan\n",
        log_path().display()
    );
    show_error_box("VHD(X) Tool", &msg);

    // 图形栈起不来时别让人干瞪眼：问一句要不要直接开命令行窗口，
    // 在 PE 里双击运行也能马上干活（命令行版功能与界面一致）。
    if ask_yes_no(
        "VHD(X) Tool",
        "是否现在打开命令行窗口（vhd1k.exe 在同目录，功能与界面相同）？",
    ) {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let mut cmd = std::process::Command::new("cmd.exe");
        cmd.current_dir(&dir)
            .arg("/k")
            .arg("title vhd1k 命令行 && vhd1k.exe --help && echo. && echo 常用：vhd1k.exe create D:\\vhd\\win.vhdx --size-gb 40 --letter W");
        let _ = cmd.spawn();
    }
    std::process::exit(1);
}

/// 图形环境诊断：关键 DLL 是否存在 + 每个后端能枚举到几个适配器。
/// 只在界面起不来时调用，不影响正常启动。
fn graphics_diag() -> String {
    use eframe::egui_wgpu::wgpu;

    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    let sys32 = std::path::Path::new(&windir).join("System32");
    let mut s = String::from("—— 图形环境诊断 ——\n");
    if windir.to_ascii_uppercase().starts_with("X:") {
        s.push_str("环境：疑似 WinPE（系统目录在 X:）\n");
    }
    for dll in [
        "dxgi.dll",
        "d3d12.dll",
        "d3d12core.dll",
        "d3d10warp.dll",
        "d3d11.dll",
        "vulkan-1.dll",
        "opengl32.dll",
        "d3dcompiler_47.dll",
    ] {
        s.push_str(&format!(
            "{dll}: {}\n",
            if sys32.join(dll).is_file() { "有" } else { "缺失" }
        ));
    }
    for (name, be) in [
        ("DX12", wgpu::Backends::DX12),
        ("Vulkan", wgpu::Backends::VULKAN),
    ] {
        let inst = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: be,
            ..Default::default()
        });
        let list = inst.enumerate_adapters(be);
        s.push_str(&format!("后端 {name}：{} 个适配器", list.len()));
        for a in &list {
            let i = a.get_info();
            s.push_str(&format!("〔{} / {:?}〕", i.name, i.device_type));
        }
        s.push('\n');
    }
    s
}

#[cfg(test)]
static ERR_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn 报错行按前缀识别() {
        assert!(is_error_line("[失败] diskpart 退出码 1"));
        assert!(is_error_line(r"[警告] 没找到离线 \Boot\BCD"));
        assert!(is_error_line("  [error] 后端起不来"));
        assert!(is_error_line("[panic] 索引越界"));
        assert!(is_error_line("[变化] 加入启动菜单 未生效：拒绝访问"));
        assert!(!is_error_line("[开始] 合并差分子盘"));
        assert!(!is_error_line("[完成] 已写入启动项"));
        assert!(!is_error_line("[操作] 设为默认"));
    }

    #[test]
    fn 时间戳形状固定() {
        let s = stamp();
        assert_eq!(s.len(), 19, "长度应为 yyyy-MM-dd HH:mm:ss：{s}");
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[7..8], "-");
        assert_eq!(&s[10..11], " ");
        assert_eq!(&s[13..14], ":");
        assert!(s.starts_with("20"), "年份看着不对：{s}");
    }

    #[test]
    fn 追加写带bom且逐行加时间戳() {
        let p = std::env::temp_dir().join("vhd1k_logtest_append.log");
        let _ = std::fs::remove_file(&p);
        append_utf16(&p, "[开始] 测试操作");
        append_utf16(&p, "[失败] 测试失败\n第二行");
        let b = std::fs::read(&p).unwrap();
        assert_eq!(&b[..2], &[0xFF, 0xFE], "首次写入要补 BOM");
        let units: Vec<u16> = b[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let txt = String::from_utf16(&units).unwrap();
        assert!(txt.contains("[开始] 测试操作"));
        assert!(txt.contains("[失败] 测试失败"));
        // 两行都要有自己的时间戳，不能只有第一行带
        let stamped = txt.lines().filter(|l| l.starts_with('[')).count();
        assert_eq!(stamped, 3, "3 行内容各自要带时间戳：{txt}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn 错误日志路径与主日志同目录() {
        let main = log_path();
        let err = err_path();
        assert_eq!(main.parent(), err.parent());
        assert_eq!(err.file_name().unwrap(), ERR_NAME);
    }
}

#[cfg(test)]
mod err_tests {
    use super::*;

    fn read_utf16(p: &std::path::Path) -> String {
        let b = std::fs::read(p).unwrap();
        assert_eq!(&b[..2], &[0xFF, 0xFE]);
        let u: Vec<u16> = b[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u).unwrap()
    }

    #[test]
    fn 报错记录带操作名与上下文() {
        let _g = ERR_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::remove_file(err_path());
        let ctx = vec![
            "[开始] 合并差分子盘 C:\\a.vhdx".to_string(),
            "[操作] 执行 diskpart".to_string(),
        ];
        err_record(&ctx, "[失败] diskpart 退出码 1");
        let t = read_utf16(&err_path());
        let h = err_header_text();
        assert!(h.contains(concat!("vhd1k-gui ", env!("CARGO_PKG_VERSION"), " 错误日志")), "要带版本头：{h}");
        assert!(h.contains("操作日志："), "要写明操作日志在哪：{h}");
        assert!(t.contains("==== 报错"), "要有分隔块：{t}");
        assert!(t.contains("[开始] 合并差分子盘"), "要带上当时在做什么：{t}");
        assert!(t.contains("[上下文]"));
        assert!(t.contains("[失败] diskpart 退出码 1"));
        let _ = std::fs::remove_file(err_path());
    }

    /// 0.6.35 虚拟机 PE 现场：修复引导整体成功，只因末尾一句 `[警告] 未指定目标分区…`
    /// 就把整段写进「错误日志」，文件里一条报错都没有。警告要单独成块，别冒充报错。
    #[test]
    fn 警告单独成块不冒充报错() {
        let _g = ERR_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::remove_file(err_path());
        log_line_ctx(
            "[警告] 未指定目标分区，已跳过引导扇区修复；PE 里请在页面上选“系统分区（活动分区）”",
            None,
        );
        let t = read_utf16(&err_path());
        assert!(t.contains("==== 警告"), "警告要有自己的块头：{t}");
        assert!(!t.contains("==== 报错"), "这条不是报错：{t}");
        assert!(is_error_line("[警告] 目标卷可能选错"));
        assert_eq!(err_level("[警告] x"), Some(ErrLevel::Warn));
        assert_eq!(err_level("[失败] x"), Some(ErrLevel::Fail));
        assert_eq!(err_level("[提示] x"), None);
        let _ = std::fs::remove_file(err_path());
    }
}

#[cfg(test)]
mod log_route_tests {
    use super::*;

    fn read_utf16(p: &std::path::Path) -> String {
        let b = std::fs::read(p).unwrap();
        let u: Vec<u16> = b[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u).unwrap()
    }

    #[test]
    fn 面板报错两份日志各记一遍() {
        let _g = ERR_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::remove_file(err_path());
        let ctx = vec!["[开始] 体检 VHD 启动项".to_string()];
        log_line_ctx("[失败] 体检中断：拒绝访问", Some(&ctx));
        log_line_ctx("[开始] 体检 VHD 启动项", Some(&ctx));
        let e = read_utf16(&err_path());
        assert_eq!(e.matches("==== 报错").count(), 1, "一条报错只该记一次：{e}");
        assert!(e.contains("[开始] 体检 VHD 启动项"), "要带当时在做什么：{e}");
        let m = read_utf16(&log_path());
        assert!(m.contains("[失败] 体检中断：拒绝访问"));
        let _ = std::fs::remove_file(err_path());
    }
}

#[cfg(test)]
mod crlf_tests {
    use super::*;

    fn units_of(path: &std::path::Path) -> Vec<u16> {
        let b = std::fs::read(path).unwrap();
        assert_eq!(&b[..2], &[0xFF, 0xFE], "必须是 UTF-16LE + BOM");
        b[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect()
    }

    fn lone_cr_count(u: &[u16]) -> usize {
        let mut n = 0;
        for (i, c) in u.iter().enumerate() {
            if *c != 0x000D {
                continue;
            }
            let prev_cr = i > 0 && u[i - 1] == 0x000D;
            let next_lf = u.get(i + 1) == Some(&0x000A);
            if !prev_cr && !next_lf {
                n += 1;
            }
        }
        n
    }

    #[test]
    fn 裸cr被拆成独立行且不残留() {
        let p = std::env::temp_dir().join("vhd1k_crlf_append.log");
        let _ = std::fs::remove_file(&p);
        // diskpart 进度行就是这样：一行里夹着裸 CR
        append_utf16(&p, "进度 0 百分比\r进度 100 百分比\r\n完成");
        let u = units_of(&p);
        assert_eq!(lone_cr_count(&u), 0, "不能再有裸 CR");
        let text = String::from_utf16(&u).unwrap();
        let stamped = text.lines().filter(|l| l.starts_with('[')).count();
        assert_eq!(stamped, 3, "应按 3 行分别加时间戳：{text}");
        assert!(text.contains("进度 0 百分比"));
        assert!(text.contains("进度 100 百分比"));
        assert!(text.contains("完成"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn 老日志启动时规整成crlf() {
        let p = std::env::temp_dir().join("vhd1k_crlf_normalize.log");
        let _ = std::fs::remove_file(&p);
        // 手工造一份混了裸 CR 的老文件（模拟 0.6.16 写出来的样子）
        let mut raw: Vec<u8> = vec![0xFF, 0xFE];
        for u in "第一行\r\n第二行\r第三行\n第四行"
            .encode_utf16()
        {
            raw.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&p, &raw).unwrap();
        normalize_log_file(&p);
        let u = units_of(&p);
        assert_eq!(lone_cr_count(&u), 0, "规整后不应再有裸 CR");
        let text = String::from_utf16(&u).unwrap();
        for k in ["第一行", "第二行", "第三行", "第四行"] {
            assert!(text.contains(k), "内容不能丢：{k}");
        }
        assert_eq!(text.matches("\r\n").count(), 3, "四行之间应正好 3 个 CRLF");
        // 再跑一次不应改变任何东西（幂等）
        normalize_log_file(&p);
        assert_eq!(std::fs::read(&p).unwrap(), {
            let mut again: Vec<u8> = vec![0xFF, 0xFE];
            for u in text.encode_utf16() {
                again.extend_from_slice(&u.to_le_bytes());
            }
            again
        });
        let _ = std::fs::remove_file(&p);
    }
}

/// PE / 无显卡驱动时 wgpu 起不来是常态，这条必须只进操作日志，不能进错误日志。
#[cfg(test)]
mod render_fallback_tests {
    use super::*;

    #[test]
    fn wgpu降级信息不算报错() {
        let line = "[提示] 后端 wgpu(D3D12/Vulkan，含 WARP 软件光栅) 起不来：WGPU error: Failed to create wgpu adapter（PE 或没装显卡驱动时属正常，自动改用软件渲染）";
        assert!(!is_error_line(line), "这条不该进错误日志：{line}");
    }

    #[test]
    fn 软件渲染也失败仍算报错() {
        assert!(is_error_line("[error] 软件渲染也失败：无法创建窗口"));
    }
}

#[cfg(test)]
mod pf_preview_tests {
    use super::*;

    /// 落位预告不能逐帧扫卷（26 次 Win32 调用），也不能因为没扫到盘就崩：
    /// 只要文案能出来、里面带当前系统盘符，就是对的。缓存命中时内容必须一致。
    #[test]
    fn 落位预告能出文案且走缓存() {
        let ctx = egui::Context::default();
        let mut app = App::new_with_ctx(&ctx);
        let sys = core::win::system_drive().unwrap_or('C');
        let a = app.pf_preview_line();
        assert!(!a.is_empty(), "预告文案不能是空的");
        assert!(
            a.contains(&format!("{sys}:")),
            "文案要写明当前系统盘 {sys}:，实际：{a}"
        );
        assert!(
            a.contains("页面文件"),
            "文案要提到页面文件落位，实际：{a}"
        );
        // 缓存命中：3 秒内重复调用必须逐字一致
        println!("这台机器上的预告：{a}");
        let b = app.pf_preview_line();
        assert_eq!(a, b, "3 秒缓存内文案应保持不变");
        assert!(app.pf_preview.is_some(), "算过之后要写进缓存字段");
    }
}
