//! vhd1k —— 命令行版 VHD 一键工具。
//! 先把能力做扎实，GUI 只是这层之上的壳。

use std::path::PathBuf;
use std::process::ExitCode;

mod args;
mod console_out;
mod help;


use vhd_bcd as bcd;
use vhd_core::{self as core, Format, NewDisk};

#[derive(Debug)]
enum Cmd {
    Create {
        path: PathBuf,
        size_gb: u64,
        fixed: bool,
        letter: Option<char>,
        label: String,
        no_partition: bool,
    },
    Diff {
        parent: PathBuf,
        child: Option<PathBuf>,
        letter: Option<char>,
    },
    Merge {
        child: PathBuf,
        depth: u32,
    },
    Info {
        path: PathBuf,
    },
    Attach {
        path: PathBuf,
        ro: bool,
        letter: Option<char>,
    },
    Detach {
        path: PathBuf,
    },
    Compact {
        path: PathBuf,
        quiet: bool,
    },
    Tune {
        letter: char,
    },
    ExpandGuard {
        action: String,
    },
    Bcd {
        store: Option<PathBuf>,
        sub: BcdCmd,
    },
    Repair {
        scan: bool,
        windows: Option<char>,
        esp: Option<char>,
        auto_esp: bool,
        bios: bool,
        add_vhdx: bool,
        vhd_dir: Vec<String>,
    },
    Install {
        vhd: Option<PathBuf>,
        letter: Option<char>,
        source: PathBuf,
        index: u32,
        list: bool,
        esp: Option<char>,
        bios: bool,
        desc: Option<String>,
        no_tune: bool,
        no_win7fix: bool,
    },
    Pagefile {
        to: Option<char>,
        init: Option<u64>,
        max: Option<u64>,
        keep_dump: bool,
        offline: Option<String>,
    },
    Check {
        path: PathBuf,
        size_gb: u64,
    },
}

#[derive(Debug)]
enum BcdCmd {
    List,
    Add {
        vhd: PathBuf,
        desc: Option<String>,
        efi: bool,
    },
    Remove {
        id: String,
        force: bool,
    },
    Backup {
        dir: PathBuf,
    },
    Restore {
        file: PathBuf,
    },
    Show {
        all: bool,
    },
    Set {
        id: String,
        key: String,
        value: String,
    },
    Del {
        id: String,
        key: String,
    },
    Default {
        id: String,
    },
    Timeout {
        secs: u32,
    },
    Order {
        ids: Vec<String>,
    },
    Dedup,
    Health {
        fix: bool,
    },
    Fw {
        sub: FwCmd,
    },
}

#[derive(Debug)]
enum FwCmd {
    List,
    Order {
        ids: Vec<String>,
    },
    Next {
        id: String,
    },
    Del {
        id: String,
        force: bool,
    },
    Nvram,
}

fn main() -> ExitCode {
    // 启动自检：只提示，不阻断（企业环境里常被二次打包，硬拦反而误伤）
    if matches!(
        core::integrity::check(),
        core::integrity::Integrity::Modified
    ) {
        ep!("[警告] 程序文件已被修改，不是原始发布版本，请从官方发布包重新获取");
    }
    // R-10：混淆 KEY 与生成脚本不一致时，混淆出来的路径/注册表键会变成乱码，
    // 与其让用户看到“找不到指定文件”这种误导性报错，不如在入口就说清楚。
    if !core::obf::key_ok() {
        ep!("[警告] 混淆数据与程序版本不匹配（KEY 标记校验失败），请使用官方发布包；继续运行可能出现路径/注册表操作异常");
    }
    match run(args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            ep!("[失败] {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cmd: Cmd) -> Result<(), String> {
    let mut log: Vec<String> = Vec::new();
    let res = match cmd {
        Cmd::Create {
            path,
            size_gb,
            fixed,
            letter,
            label,
            no_partition,
        } => {
            let mut d = NewDisk::new(path, size_gb * 1024);
            d.expandable = !fixed;
            d.letter = letter;
            d.label = label;
            d.prep_partition = !no_partition;
            core::create_disk(&d, &mut log).map_err(|e| e.to_string())
        }
        Cmd::Diff {
            parent,
            child,
            letter,
        } => {
            let child = child.unwrap_or_else(|| core::suggest_child_name(&parent));
            pl!("子盘: {}", child.display());
            // 建完立刻把引导改到子盘（与 GUI 同一套逻辑）：忘了加子盘启动项就重启，
            // 一进父盘写一次，所有子盘当场全废。
            core::create_diff(&parent, &child, letter, &mut log)
                .map_err(|e| e.to_string())?;
            match bcd::adopt_child_entry(&parent, &child, None, &mut log) {
                Ok(id) => pl!("启动项已改到子盘 {id}"),
                Err(e) => {
                    log.push(format!("[警告] 差分盘已创建，但启动项没能改到子盘：{e}"));
                    log.push(
                        "在给子盘加启动项之前不要重启进父盘：父盘被写一次，所有子盘立刻失效。"
                            .to_string(),
                    );
                }
            }
            Ok(())
        }
        Cmd::Merge { child, depth } => {
            core::merge(&child, depth, &mut log).map_err(|e| e.to_string())
        }
        Cmd::Info { path } => {
            let vi = core::vhd_info(&path).map_err(|e| e.to_string())?;
            pl!("文件      {}", path.display());
            pl!("格式      {}", vi.format);
            pl!("类型      {}", vi.type_text());
            pl!("虚拟大小  {:.1} GB", vi.size as f64 / 1024.0 / 1024.0 / 1024.0);
            if let Some(ts) = vi.timestamp {
                pl!("文件时间戳 {}", core::vhd_time_text(ts));
            }
            if let Some(p) = &vi.parent {
                pl!("父盘      {p}");
                if let Some(ts) = vi.parent_timestamp {
                    pl!("父盘当时  {}", core::vhd_time_text(ts));
                }
            }
            // 差分链的问题统一由 chain_problems 报（读不到父盘 / 父盘不在原路径都在里面），
            // 这里不再重复喊一遍。
            for problem in core::chain_problems(&path) {
                pl!("[警告] {problem}");
            }
            Ok(())
        }
        Cmd::Attach { path, ro, letter } => {
            core::attach(&path, ro, letter, &mut log).map_err(|e| e.to_string())
        }
        Cmd::Detach { path } => core::detach(&path, &mut log).map_err(|e| e.to_string()),
        Cmd::Compact { path, quiet } => {
            let (before, after) = core::compact(&path, &mut log).map_err(|e| e.to_string())?;
            let mb = |b: u64| b as f64 / 1024.0 / 1024.0;
            pl!(
                "压缩完成：{:.1} MB -> {:.1} MB（{}）",
                mb(before),
                mb(after),
                if after < before {
                    format!("回收 {:.1} MB", mb(before - after))
                } else {
                    "没有可回收的空间".to_string()
                }
            );
            if !quiet {
                pl!(
                    "提示：若回收很少，请在 guest 里对系统盘执行 `defrag C: /X`（或 `Optimize-Volume -ReTrim`）后再压缩一次。"
                );
            }
            Ok(())
        }
        Cmd::Tune { letter } => match core::tune(letter, &mut log) {
            Ok(report) => {
                let pf = report.pf_letter;
                pl!(
                    "已对 {letter}: 应用瘦身设置；页面文件 → {pf}:（{}～{} MB，重启后生效）",
                    report.pf_min, report.pf_max
                );
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Cmd::ExpandGuard { action } => {
            match action.trim().to_ascii_lowercase().as_str() {
                "off" | "0" | "disable" => {
                    core::set_expand_on_mount(false, &mut log).map_err(|e| e.to_string())?
                }
                "on" | "1" | "enable" => {
                    core::set_expand_on_mount(true, &mut log).map_err(|e| e.to_string())?
                }
                _ => {}
            }
            match core::expand_on_mount() {
                Some(true) => pl!("当前状态：挂载时会撑满动态盘（不推荐）"),
                Some(false) => pl!("当前状态：挂载时不撑满，动态盘按实际写入增长（推荐）"),
                None => pl!("当前状态：未配置，按系统默认（不撑满）"),
            }
            Ok(())
        }
        Cmd::Bcd { store, sub } => run_bcd(sub, store),
        Cmd::Install {
            vhd,
            letter,
            source,
            index,
            list,
            esp,
            bios,
            desc,
            no_tune,
            no_win7fix,
        } => run_install(vhd, letter, source, index, list, esp, bios, desc, no_tune, no_win7fix),
        Cmd::Repair {
            scan,
            windows,
            esp,
            auto_esp,
            bios,
            add_vhdx,
            vhd_dir,
        } => run_repair(scan, windows, esp, auto_esp, bios, add_vhdx, vhd_dir),
        Cmd::Pagefile {
            to,
            init,
            max,
            keep_dump,
            offline,
        } => {
            // `--offline` 显式指定：读另一个系统（例如某个 VHDX 里的系统）的配置，
            // 挂它的 SYSTEM 注册表离线读，不影响当前系统。
            if let Some(spec) = offline {
                let root = offline_win_root(&spec);
                let s = core::pagefile::status_line_offline(&root)?;
                pl!("离线系统页面文件：{}", s);
                pl!("（来源：{} 的离线注册表）", root.display());
                if to.is_some() {
                    return Err("--offline 只读；要改请进那个系统里改".to_string());
                }
                return Ok(());
            }
            // PE 里 HKLM 是 PE 自己的注册表，读出来是 X:\pagefile.sys，跟目标系统无关。
            // 改为挂载目标系统的 SYSTEM hive 离线读取（2026-12-18 虚拟机 PE 现场）。
            if core::win::is_pe() {
                let rep = bcd::scan();
                match rep.windows.first() {
                    Some(w) => {
                        let root = format!("{}:\\Windows", w.letter);
                        match core::pagefile::status_line_offline(std::path::Path::new(&root)) {
                            Ok(s) => pl!("目标系统（{}:）页面文件：{}", w.letter, s),
                            Err(e) => pl!("未能读取目标系统页面文件设置：{e}"),
                        }
                        pl!("（当前运行在 PE 里，读的是 {}: 的离线注册表）", w.letter);
                    }
                    None => pl!("运行在 PE 里且没扫描到目标 Windows 安装，页面文件这一段跳过"),
                }
                if to.is_some() {
                    return Err(
                        "PE 里不支持直接改页面文件：请进目标系统后用 vhd1k pagefile --to D 改"
                            .to_string(),
                    );
                }
                return Ok(());
            }
            pl!("当前页面文件：{}", core::pagefile::status_line());
            if let Some(letter) = to {
                let (s_init, s_max) = core::pagefile::suggest_sizes();
                let init = init.unwrap_or(s_init);
                let max = max.unwrap_or(if init >= s_max { init } else { s_max });
                core::pagefile::move_to(letter, init, max, keep_dump, &mut log)?;
                pl!("设置完成，重启后生效");
            }
            Ok(())
        }
        Cmd::Check { path, size_gb } => {
            let pre = core::precheck(&path, size_gb * 1024).map_err(|e| e.to_string())?;
            pl!("{}", pre.summary());
            pl!("NTFS 要求: {}", if pre.fs_ok { "通过" } else { "不通过" });
            pl!("容量够用  : {}", if pre.free_ok { "通过" } else { "不通过" });
            pl!("管理员权限: {}", if core::is_admin() { "是" } else { "否" });
            Ok(())
        }
    };

    for l in &log {
        let t = l.trim();
        if !t.is_empty() {
            pl!("{t}");
        }
    }
    res
}

/// 危险操作前的交互确认（审查报告 R-01）。
///
/// `--force` 直接放行；否则问一句，回车或其他任意输入都按“取消”处理。
/// 非交互环境（管道、计划任务）读不到输入时同样取消，宁可失败也不要误删启动项。
fn confirm_or_abort(action: &str, force: bool) -> bool {
    if force {
        return true;
    }
    use std::io::{BufRead, Write};
    print!("{action}\n继续请输入 y 再回车（其它任意输入取消）：");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "是"
    )
}

#[allow(clippy::too_many_arguments)]
fn run_install(
    vhd: Option<PathBuf>,
    letter: Option<char>,
    source: PathBuf,
    index: u32,
    list: bool,
    esp: Option<char>,
    bios: bool,
    desc: Option<String>,
    no_tune: bool,
    no_win7fix: bool,
) -> Result<(), String> {
    // 只列版本：挂 ISO（如果不是 wim）-> dism /Get-WimInfo
    if list {
        let mut guard: Option<bcd::install::IsoMount> = None;
        let mut root = source.clone();
        if source.is_file() && bcd::install::find_image_file(&source).is_none() {
            let g = bcd::install::mount_iso_guard(&source).map_err(|e| e.to_string())?;
            pl!("已挂载 ISO -> {}:", g.letter);
            root = PathBuf::from(format!("{}:\\", g.letter));
            guard = Some(g);
        }
        let res = (|| -> Result<(), String> {
            let wim = bcd::install::find_image_file(&root)
                .ok_or_else(|| "安装源里找不到装镜像（认 sources\\install.wim|esd，也认目录里唯一的 *.wim/*.esd/*.swm）".to_string())?;
            pl!("映像：{}", wim.display());
            for img in bcd::install::wim_info(&wim).map_err(|e| e.to_string())? {
                pl!("  {:>2}  {}  <{}>", img.index, img.name, img.description);
            }
            Ok(())
        })();
        // guard 在这里 drop，ISO 一定会卸载（成功或失败都卸）
        drop(guard);
        return res;
    }

    let letter = letter.ok_or_else(|| {
        "请用 --letter 指定 VHD 当前挂载的盘符（vhd1k.exe attach 之后盘符就是它）".to_string()
    })?;
    let vhd = vhd.ok_or_else(|| "请用 --vhd 指定目标 VHD 文件".to_string())?;
    let mut opt = bcd::InstallOptions::new(&vhd, letter, &source);
    opt.index = index;
    // 以前是 opt.uefi = !bios：不写 --bios 就强行按 UEFI 装，BIOS 机器上 bcdboot 会写错引导。
    // 现在默认跟随当前固件（InstallOptions::new 已按 is_uefi() 判定），只有显式 --bios 才降级。
    if bios {
        opt.uefi = false;
    }
    opt.esp = esp;
    opt.tune = !no_tune;
    opt.win7_compat = !no_win7fix;
    if let Some(d) = desc {
        opt.description = d;
    }
    let mut log: Vec<String> = Vec::new();
    let mut progress = |s: String| pl!("{s}");
    let msg = bcd::install(&opt, &mut log, &mut progress).map_err(|e| e.to_string())?;
    for l in &log {
        let t = l.trim();
        if !t.is_empty() {
            pl!("{t}");
        }
    }
    pl!("{msg}");
    Ok(())
}

fn run_repair(
    scan_only: bool,
    windows: Option<char>,
    esp: Option<char>,
    auto_esp: bool,
    bios: bool,
    add_vhdx: bool,
    vhd_dirs: Vec<String>,
) -> Result<(), String> {
    let rep = bcd::scan();
    pl!(
        "固件类型: {}",
        if rep.uefi {
            "UEFI"
        } else {
            "BIOS/Legacy"
        }
    );

    if rep.windows.is_empty() {
        pl!("没有扫描到 Windows 安装（判据：卷内有 \\Windows\\System32\\ntoskrnl.exe）");
    } else {
        pl!("检测到的 Windows 安装:");
        for w in &rep.windows {
            let ver = if w.version.is_empty() {
                "版本未知"
            } else {
                w.version.as_str()
            };
            let modes = match (w.efi, w.bios) {
                (true, true) => "UEFI / BIOS",
                (true, false) => "UEFI",
                (false, true) => "BIOS",
                (false, false) => "无法判断",
            };
            pl!(
                "  {}:  {}  {}   可用引导: {}",
                w.letter,
                w.family(),
                ver,
                modes
            );
        }
        if let Some(x) = rep.pe_skipped {
            pl!("  （运行在 PE 里，已跳过 PE 自身系统盘 {x}:）");
        }
    }

    if rep.esps.is_empty() {
        pl!("没有检测到 ESP（判据：FAT32 + GPT 类型 GUID c12a7328-f81f-11d2-ba4b-00a0c93ec93b + \\EFI\\Microsoft\\Boot）。");
    } else {
        pl!("检测到的 ESP / 系统分区:");
        for e in &rep.esps {
            pl!(
                "  {}  {}  {}   BCD: {}",
                e.label(),
                e.position(),
                e.root(),
                if e.has_bcd { "已存在" } else { "缺失" }
            );
        }
    }

    // 无效 VHD 启动项：指向已删文件的条目必须在扫描结果里露出来，否则用户
    // 只会看到“一切正常”，然后去菜单里选中一个根本起不来的项。
    if rep.bad_entries.is_empty() {
        pl!("已有 VHD 启动项：未发现无效项");
    } else {
        pl!("已有 VHD 启动项里有 {} 条无效：", rep.bad_entries.len());
        for it in &rep.bad_entries {
            pl!("  {}  {}", it.id, it.title);
            for p in &it.problems {
                pl!("    · {p}");
            }
        }
        pl!("  删掉它们：vhd1k.exe bcd del <标识符>   （或界面「启动管理」里删）");
    }

    if scan_only {
        return Ok(());
    }

    let mut log: Vec<String> = Vec::new();

    if let Some(win_letter) = windows {
        let uefi = !bios && rep.uefi;
        let mut target = esp.or_else(|| {
            if uefi {
                rep.esps.first().and_then(|e| e.letter)
            } else {
                None
            }
        });
        if uefi && target.is_none() && auto_esp {
            pl!("未找到带盘符的 ESP，正在自动挂载…");
            match bcd::mount_esp('S') {
                Ok(l) => {
                    pl!("ESP 已挂载到 {l}:");
                    target = Some(l);
                }
                Err(e) => pl!("自动挂载失败：{e}"),
            }
        }
        if uefi && target.is_none() {
            return Err(
                "UEFI 修复需要目标 ESP 盘符：请加 --auto-esp 自动挂载，或用 --esp S 指定".to_string(),
            );
        }
        if !uefi && target.is_none() {
            // BIOS 修复不指定目标分区 = 写到“当前系统分区”，PE 里就是 PE 自己的介质
            let cands = bcd::boot_partitions();
            if cands.is_empty() {
                pl!("[警告] 没找到带 bootmgr / \\Boot 的分区；本次会写到当前系统所在分区，PE 里请改用手动指定");
            } else {
                pl!("[提示] BIOS 修复应指定系统分区（活动分区），已发现的候选：");
                for p in &cands {
                    pl!("  {}", p.label());
                }
                pl!("  本次未指定，将写到当前系统分区；要指定请加 --esp <上面的盘符>");
            }
        }
        pl!(
            "开始修复：bcdboot {}:\\Windows /f {} {}",
            win_letter,
            if uefi { "UEFI" } else { "BIOS" },
            target.map_or_else(|| "（写活动分区）".to_string(), |t| format!("/s {t}:"))
        );
        bcd::repair_boot(win_letter, target, uefi, &mut log).map_err(|e| e.to_string())?;
        pl!("引导修复完成");
        // 修完复查：菜单里的 VHD 条目可能本来就写错（UEFI 上写了 winload.exe），当场报出来
        pl!();
        pl!("[复查] 体检 VHD 启动项：");
        let store = target
            .map(|t| PathBuf::from(format!("{t}:\\EFI\\Microsoft\\Boot\\BCD")))
            .filter(|p| p.is_file());
        match bcd::health_check(store.as_deref()) {
            Ok(items) if items.is_empty() => pl!("  通过：设备指向、加载器、差分链都没问题"),
            Ok(items) => {
                for it in &items {
                    pl!("  -- {}  {}", it.id, it.title);
                    for p in &it.problems {
                        pl!("     · {p}");
                    }
                }
                pl!(
                    "  修法：加载器不对的用 bcd health --fix 一键改；设备指向不对的删条目重加；\
                     差分链失效的删子盘重新差分"
                );
            }
            Err(e) => pl!("  体检没跑起来：{e}"),
        }
    }

    if add_vhdx {
        let files = bcd::scan_vhdx(&vhd_dirs);
        if files.is_empty() {
            pl!("没有找到 VHDX/VHD（默认扫描各盘的 \\vhd 目录，可用 --vhd-dir 追加）");
        } else {
            pl!("发现 {} 个虚拟磁盘：", files.len());
            for f in &files {
                pl!("  {}", f.display());
            }
            let (added, skipped) =
                bcd::add_vhdx_batch(&files, rep.uefi, None, &mut log).map_err(|e| e.to_string())?;
            pl!("加入引导菜单：新增 {added} 个，跳过 {skipped} 个");
        }
    }

    for l in &log {
        let t = l.trim();
        if !t.is_empty() {
            pl!("  {t}");
        }
    }
    Ok(())
}

/// 把 `--offline` 的取值统一成 `<盘符>:\Windows`，容忍 `D`、`D:`、`D:\`、`D:\Windows`。
fn offline_win_root(spec: &str) -> PathBuf {
    let t = spec.trim();
    if let Some(c) = t.chars().next().filter(|c| c.is_ascii_alphabetic()) {
        let rest: String = t.chars().skip(1).collect();
        let rest = rest.trim_start_matches(':').trim();
        if rest.is_empty() || rest == "\\" || rest == "/" {
            return PathBuf::from(format!("{}:\\Windows", c.to_ascii_uppercase()));
        }
        if rest.eq_ignore_ascii_case("\\windows") || rest.eq_ignore_ascii_case("/windows") {
            return PathBuf::from(format!("{}:\\Windows", c.to_ascii_uppercase()));
        }
    }
    PathBuf::from(t)
}

fn run_bcd(sub: BcdCmd, store: Option<PathBuf>) -> Result<(), String> {
    // bcdedit 一律要管理员。普通权限下走实时只会拿到“拒绝访问”，走离线也只是
    // 换个看不懂的卷 GUID，不如直接说清楚该去干什么（2026-12-18 本机实测）。
    if !core::win::is_admin() && !core::win::is_pe() {
        return Err(
            "需要管理员权限：请用『启动GUI（管理员）.cmd』或右键以管理员身份重开终端"
                .to_string(),
        );
    }
    // 三态要分清：实时可用 / 用离线某一份 / 一份都没有——最后一种不能含糊地
    // 说成「当前系统（实时）」，否则后面 bcdedit 会甩一句「系统找不到指定的文件」，
    // 用户完全不知道自己该干什么（2026-12-18 虚拟机 PE 现场）。
    let live_ok = bcd::live_available() && bcd::live_list_works();
    let store = match store {
        Some(p) => Some(p),
        None if live_ok => None,
        None => bcd::detect_store(),
    };
    match &store {
        Some(s) => pl!("BCD 存储: {}（离线）", s.display()),
        None if live_ok => pl!("BCD 存储: 当前系统（实时）"),
        None => {
            pl!("BCD 存储: 未找到可用存储");
            pl!("  · 实时存储打不开（PE 里没有“当前系统”的 BCD：bcdedit 报“系统找不到指定的文件”）");
            pl!("  · 所有盘符与无盘符分区上也没找到 \\EFI\\Microsoft\\Boot\\BCD 或 \\Boot\\BCD");
            pl!("  处理办法：");
            pl!("    1) 给目标系统的系统/引导分区分配一个盘符（磁盘管理），再跑一次；");
            pl!("    2) 或者直接指定：vhd1k bcd list --store C:\\Boot\\BCD");
            return Ok(());
        }
    }
    // PE 里可能有多份 BCD，按盘符顺序取第一份不代表固件启动的就是它，必须提示出来
    if store.is_some() {
        let all = bcd::store_candidates();
        if all.len() > 1 {
            pl!(
                "[提示] 找到 {} 份 BCD，当前用的是排序第一的那份（系统卷/系统盘所在磁盘优先，U 盘垫底）；\
                 改完重启没变化就换另一份：",
                all.len()
            );
            for c in &all {
                let cur = store.as_deref() == Some(c.path.as_path());
                pl!(
                    "       {}{}{}",
                    c.label(),
                    if c.suspicious() { "（可能不是固件启动的那份）" } else { "" },
                    if cur { "  <- 当前" } else { "" }
                );
            }
        }
    }
    let st = store.as_deref();

    match sub {
        BcdCmd::List => {
            // 0.6.43：数据源改成 `/enum all /v`。`/enum /v` 在现场没列出“正在运行的那条”
            // （C: 的系统条目直接从列表里消失），“在不在菜单里”改由 displayorder 判断。
            let entries = bcd::dump_everything(st).map_err(|e| e.to_string())?;
            if entries.is_empty() {
                pl!("（没有解析到启动项，可能需要在管理员控制台里查看）");
            }
            let mgr_id = bcd::boot_manager(&entries).map(|m| m.id.clone());
            let menu = bcd::menu_ids(&entries);
            // 目录 → 父子表，别为每条项都重列一次目录
            let mut dirs: std::collections::HashMap<
                std::path::PathBuf,
                std::collections::HashMap<String, std::path::PathBuf>,
            > = std::collections::HashMap::new();
            for e in &entries {
                if mgr_id.as_deref() == Some(e.id.as_str()) {
                    continue;
                }
                let dv = e.device();
                let tag = if dv.starts_with("vhd=") {
                    let is_parent = bcd::device_vhd_path(&dv)
                        .filter(|p| p.is_file())
                        .and_then(|p| {
                            let d = p.parent()?.to_path_buf();
                            let m = dirs.entry(d).or_insert_with_key(|d| bcd::children_in_dir(d));
                            bcd::parent_lookup(m, &p)
                        })
                        .is_some();
                    if is_parent {
                        "  <- VHD（父盘！已差分子盘，别启动）"
                    } else {
                        "  <- VHD"
                    }
                } else {
                    ""
                };
                let in_menu = menu.iter().any(|x| x.eq_ignore_ascii_case(&e.id));
                let menu_tag = if in_menu { "" } else { "  [菜单外]" };
                pl!(
                    "{:<40} {:<40} {}{tag}{menu_tag}",
                    e.id,
                    e.title(),
                    dv
                );
            }
            pl!("（带 [菜单外] 的是不在 displayorder 里的条目：开机会看不到，多余的用 bcd remove 清掉）");
            // 0.6.45：诊断行。列表条目对不对，一句话就能判断——
            // displayorder 里若还残留解析不到的标识符，折叠视图就会少条目。
            // 0.6.46 起只打 GUID 前 8 位并标 [OK]/[NG]（0.6.52 由 ✓/✗ 改 ASCII：
            // PE 字体缺 ✓ 字形会渲染成方框），太长会被窗口截断看不到关键那个。
            if let Some(m) = bcd::boot_manager(&entries) {
                let (_, unresolved) = bcd::menu_ids_checked(&entries);
                let short = |s: &str| {
                    s.trim_start_matches('{')
                        .split('-')
                        .next()
                        .unwrap_or(s)
                        .to_string()
                };
                let dord: Vec<String> = m
                    .display_order()
                    .iter()
                    .map(|t| {
                        let ok = entries.iter().any(|e| e.id.eq_ignore_ascii_case(t));
                        format!("{}{}", short(t), if ok { "[OK]" } else { "[NG]" })
                    })
                    .collect();
                pl!(
                    "[诊断] 条目 {} / 菜单 {} / 解析不到 {}；默认={} 顺序={}",
                    entries.len(),
                    menu.len(),
                    unresolved,
                    short(&m.val("default")),
                    dord.join(" ")
                );
                // 0.6.47：把“菜单坏了”翻译成一句人话。现场那条死 GUID 就是
                // 折叠视图少一条、开机菜单多一行点不进去的项的直接原因。
                let (_, dead) = bcd::menu_repair_plan(&entries, None);
                if !dead.is_empty() {
                    let list: Vec<String> = dead.iter().map(|t| short(t)).collect();
                    pl!(
                        "[注意] 启动菜单里有 {} 个元素指向不存在的对象：{}（开机菜单会多一行点不进去的项；GUI 里「清掉失效项」可修）",
                        dead.len(),
                        list.join(" ")
                    );
                }
                let def = m.val("default");
                if !def.is_empty()
                    && entries.iter().any(|e| e.id.eq_ignore_ascii_case(&def))
                    && !menu.iter().any(|x| x.eq_ignore_ascii_case(&def))
                {
                    pl!(
                        "[注意] 默认启动项 {} 不在启动菜单里：开机菜单里看不到它（GUI 里选中它点「补进启动菜单」）",
                        short(&def)
                    );
                }
                // 0.6.50：启动管理器自己的 resumeobject 也可能是死引用（2026-12-21 现场就是这么个情况）。
                // 只提示，不动手：它不影响开机，改它要单独一次写操作。
                if let Some((dead_ref, want)) = bcd::dangling_resume_object(&entries) {
                    match want {
                        Some(w) => pl!(
                            "[注意] 启动管理器的 resumeobject 指向不存在的对象 {}（悬空引用，不影响开机；\
                             可指回真实恢复对象 {}，GUI「体检」卡可一键修）",
                            short(&dead_ref),
                            short(&w)
                        ),
                        None => pl!(
                            "[注意] 启动管理器的 resumeobject 指向不存在的对象 {}（悬空引用，不影响开机；\
                             store 里也没有 winresume 恢复对象可指）",
                            short(&dead_ref)
                        ),
                    }
                }
            }
            Ok(())
        }
        BcdCmd::Add { vhd, desc, efi } => {
            if !vhd.exists() {
                return Err(format!("找不到 {}", vhd.display()));
            }
            let desc = desc.unwrap_or_else(|| bcd::vhd_menu_name("Windows", &vhd));
            // 以前是 efi || store_is_efi：没加 --efi 就写死 winload.exe，UEFI 机器上
            // 选中该条目会一闪退回启动菜单。现在默认交给 detect_efi 自动判定
            // （存储路径含 \EFI\ -> 模板条目自己的 path -> 当前系统 BCD -> bootmgfw.efi 是否存在）。
            let efi_opt = if efi { Some(true) } else { None };
            let (chosen, why) = bcd::detect_efi(None, st);
            let efi = efi_opt.unwrap_or(chosen);
            pl!(
                "启动方式: {}（依据：{}）",
                if efi { "UEFI / winload.efi" } else { "BIOS / winload.exe" },
                if efi_opt.is_some() { "命令行 --efi" } else { why }
            );
            if efi_opt.is_none() {
                if let Some(warn) = bcd::efi_fallback_warning(why) {
                    pl!("[警告] {warn}");
                }
            }
            // 差分盘前提检查：只提示，不阻拦（不同固件/系统版本表现不一）
            match vhd_core::vhd_info(&vhd) {
                Ok(vi) if vi.is_differencing() => {
                    pl!("[警告] 这是差分盘，父盘：{}", vi.parent.unwrap_or_else(|| "（读不到）".into()));
                    pl!("       差分盘必须在父盘“完成首次启动/OOBE、干净关机”之后创建；父盘路径不能改；");
                    pl!("       UEFI 固件下从差分盘原生启动有失败先例（退回菜单 / 0xc00000bb），失败就改用");
                    pl!("       “把子盘直接挂成虚拟机硬盘”或传统 BIOS 机器验证。");
                    for problem in vhd_core::chain_problems(&vhd) {
                        pl!("[警告] {problem}");
                    }
                }
                _ => {}
            }
            if let Some(existing) = bcd::find_vhd_entry(&vhd, st) {
                pl!("启动项已存在：{existing}（{desc}），跳过添加");
                return Ok(());
            }
            let mut clog: Vec<String> = Vec::new();
            let id = bcd::with_change_log(st, &mut clog, &format!("加入启动菜单 {}", vhd.display()), || {
                bcd::add_vhd_entry(&vhd, &desc, efi_opt, st)
            })
            .map_err(|e| e.to_string())?;
            for l in &clog {
                pl!("{l}");
            }
            pl!("已添加启动项 {id}（{desc}，{}）", if efi { "UEFI" } else { "BIOS" });
            for problem in bcd::verify_vhd_entry(&id, &vhd, st) {
                pl!("[校验失败] {problem}");
            }
            match bcd::in_display_order(&id, st) {
                Ok(true) => pl!("[菜单] 已在启动菜单（displayorder）里，开机可见"),
                Ok(false) => pl!("[菜单] 警告：不在 displayorder 里，开机菜单看不到它"),
                Err(e) => pl!("[菜单] 检查失败：{e}"),
            }
            if let Some(hint) = bcd::cross_disk_boot_hint(&vhd, st) {
                pl!("{hint}");
            }
            Ok(())
        }
        BcdCmd::Remove { id, force } => {
            if !confirm_or_abort(
                &format!("即将删除启动项 {id}（删错可能导致系统无法启动）"),
                force,
            ) {
                pl!("已取消，BCD 未改动");
                return Ok(());
            }
            let mut clog: Vec<String> = Vec::new();
            bcd::with_change_log(st, &mut clog, &format!("删除启动项 {id}"), || bcd::delete(&id, st))
                .map_err(|e| e.to_string())?;
            for l in &clog {
                pl!("{l}");
            }
            pl!("已删除 {id}");
            Ok(())
        }
        BcdCmd::Backup { dir } => {
            let p = bcd::backup(&dir, st).map_err(|e| e.to_string())?;
            pl!("BCD 已备份到 {}", p.display());
            Ok(())
        }
        BcdCmd::Restore { file } => {
            bcd::restore(&file, st).map_err(|e| e.to_string())?;
            pl!("已从 {} 还原 BCD", file.display());
            Ok(())
        }
        BcdCmd::Show { all } => {
            let v = if all {
                bcd::dump_everything(st).map_err(|e| e.to_string())?
            } else {
                bcd::dump_all(st).map_err(|e| e.to_string())?
            };
            for e in v {
                pl!("-- {}  {}", e.id, e.title());
                for (k, val) in &e.fields {
                    if k == "identifier" {
                        continue;
                    }
                    let shown = if val.is_empty() { "（空）" } else { val };
                    pl!("   {:<26} {}", k, shown);
                }
                pl!();
            }
            Ok(())
        }
        BcdCmd::Set { id, key, value } => {
            bcd::set_element(&id, &key, &value, st).map_err(|e| e.to_string())?;
            pl!("已设置 {id} 的 {key} = {value}");
            Ok(())
        }
        BcdCmd::Del { id, key } => {
            bcd::delete_element(&id, &key, st).map_err(|e| e.to_string())?;
            pl!("已删除 {id} 的 {key}");
            Ok(())
        }
        BcdCmd::Default { id } => {
            let mut clog: Vec<String> = Vec::new();
            bcd::with_change_log(st, &mut clog, &format!("设默认启动项 {id}"), || bcd::set_default(&id, st))
                .map_err(|e| e.to_string())?;
            for l in &clog {
                pl!("{l}");
            }
            pl!("默认启动项已设为 {id}");
            Ok(())
        }
        BcdCmd::Timeout { secs } => {
            bcd::set_timeout(secs, st).map_err(|e| e.to_string())?;
            pl!("启动菜单超时已设为 {secs} 秒");
            Ok(())
        }
        BcdCmd::Order { ids } => {
            bcd::set_display_order(&ids, st).map_err(|e| e.to_string())?;
            pl!("启动顺序已更新：{}", ids.join(" "));
            Ok(())
        }
        BcdCmd::Dedup => {
            let mut log = Vec::new();
            let n = bcd::remove_duplicates(st, &mut log).map_err(|e| e.to_string())?;
            for line in &log {
                pl!("{line}");
            }
            pl!("清理完成：删除 {n} 条重复引导");
            Ok(())
        }
        BcdCmd::Health { fix } => {
            let items = bcd::health_check(st).map_err(|e| e.to_string())?;
            if items.is_empty() {
                pl!("体检通过：所有 VHD 启动项的设备指向、加载器、差分链都没问题");
                return Ok(());
            }
            for it in &items {
                pl!("-- {}  {}", it.id, it.title);
                for p in &it.problems {
                    pl!("   · {p}");
                }
                if fix {
                    if let Some(want) = it.fix_loader {
                        match bcd::fix_loader_path(&it.id, want, st) {
                            Ok(()) => pl!(
                                "   [已修正] 加载器改为 {}",
                                if want { "winload.efi" } else { "winload.exe" }
                            ),
                            Err(e) => pl!("   [修正失败] {e}"),
                        }
                    }
                }
            }
            let fixable = items.iter().filter(|i| i.fix_loader.is_some()).count();
            pl!();
            pl!("共 {} 条有问题，其中 {fixable} 条只改加载器路径就能修（加 --fix 执行）", items.len());
            Ok(())
        }
        BcdCmd::Fw { sub } => {
            match sub {
                FwCmd::List => {
                    let v = bcd::dump_firmware().map_err(|e| e.to_string())?;
                    let mgr = v.iter().find(|e| e.id.eq_ignore_ascii_case("{fwbootmgr}"));
                    let order = bcd::ordered_ids(mgr, &v);
                    for id in order {
                        if let Some(e) = v.iter().find(|x| x.id.eq_ignore_ascii_case(&id)) {
                            pl!("{:<40} {:<34} {}", id, e.title(), e.device());
                        }
                    }
                    if let Some(m) = mgr {
                        pl!();
                        pl!("超时: {}", if m.val("timeout").is_empty() { "（未设置）".to_string() } else { m.val("timeout") });
                    }
                }
                FwCmd::Order { ids } => {
                    // 全给数字（如 0003 0000 0001）时走 NVRAM 直写，不依赖 bcdedit
                    let nums: Option<Vec<u16>> = ids
                        .iter()
                        .map(|s| {
                            let t = s.trim_start_matches("Boot").trim_start_matches("boot");
                            u16::from_str_radix(t, 16).ok()
                        })
                        .collect();
                    match nums {
                        Some(n) if !n.is_empty() => {
                            bcd::nvram_set_order(&n).map_err(|e| e.to_string())?;
                            pl!(
                                "BootOrder 已更新（NVRAM）：{}",
                                n.iter()
                                    .map(|i| format!("{i:04X}"))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            );
                        }
                        _ => {
                            bcd::fw_set_order(&ids).map_err(|e| e.to_string())?;
                            pl!("固件启动顺序已更新：{}", ids.join(" "));
                        }
                    }
                }
                FwCmd::Next { id } => {
                    bcd::fw_set_next(&id).map_err(|e| e.to_string())?;
                    pl!("下一次启动将进入 {id}");
                }
                FwCmd::Del { id, force } => {
                    if !confirm_or_abort(
                        &format!("即将删除固件启动项 {id}（直接改 NVRAM，删错可能进不了系统）"),
                        force,
                    ) {
                        pl!("已取消，NVRAM 未改动");
                        return Ok(());
                    }
                    bcd::fw_delete(&id).map_err(|e| e.to_string())?;
                    pl!("已删除固件启动项 {id}");
                }
                FwCmd::Nvram => {
                    // BIOS/Legacy 机器压根没有 Boot#### 这类 UEFI 变量，读到“空”是正常的，
                    // 不能再提示“需要管理员”，那是误导（2026-12-18 虚拟机 PE 现场）。
                    if !core::win::is_uefi() {
                        pl!("当前固件是 BIOS/Legacy，不使用 UEFI 的 Boot#### 变量，本段跳过；");
                        pl!("BIOS 机器的启动顺序看 bcd fw list，改顺序用 bcd fw order。");
                        return Ok(());
                    }
                    let nv = bcd::firmware_boot_entries();
                    if nv.is_empty() {
                        if bcd::nvram_readable() {
                            pl!("固件 NVRAM 里没有启动项（BootOrder 为空）。");
                        } else {
                            pl!("没有读到 Boot#### 变量：读 UEFI 变量需要管理员（SeSystemEnvironmentPrivilege）。请以管理员身份重开终端。");
                        }
                        return Ok(());
                    }
                    for n in &nv {
                        pl!(
                            "{}  {:<24}  {}",
                            n.var(),
                            n.description,
                            n.attrs()
                        );
                        pl!(
                            "    启动文件  {}",
                            if n.file_path.is_empty() {
                                "（未解析）"
                            } else {
                                n.file_path.as_str()
                            }
                        );
                        let pos = n.position();
                        if !pos.is_empty() {
                            pl!("    {pos}");
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

#[allow(dead_code)]
fn hint_format(f: Format) -> &'static str {
    f.label()
}
