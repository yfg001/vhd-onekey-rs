# 0.6.55 / 7.1：把 install() 540 行拆成 5 个阶段函数（纯结构改动，日志文案不动）
$ErrorActionPreference = "Stop"
$p = "D:\DoubaoWork\vhd-onekey-rs\crates\vhd-bcd\src\install.rs"
$lines = [IO.File]::ReadAllLines($p, [Text.Encoding]::UTF8)

function Slice([int]$from, [int]$to) { ($lines[($from-1)..($to-1)]) -join "`r`n" }

# 原始行号（1 基）：
#  552-559  函数签名 + ensure_admin + w
#  560-650  前置校验体
#  652-696  安装源体
#  698-743  应用映像 + 离线瘦身体
#  745-823  引导体（含 Win7 兼容）
#  825-1082 启动项 / 去重 / 菜单 / 首次启动脚本
$head    = ($lines[0..550]) -join "`r`n"
$tail    = ($lines[1087..($lines.Count-1)]) -join "`r`n"
$pre     = Slice 560 650
$src     = Slice 652 696
$apply   = Slice 698 743
$boot    = Slice 745 823
$point   = Slice 825 1082

$new = @"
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
    let desc = point_and_menu(opt, w, esp, &sys_name, log)?;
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
$pre
    Ok(())
}

/// 第二阶段：解析安装源。ISO 挂载（守卫由调用方持有）、目录/单文件两种入口都归一成 `search_root`。
struct Source {
    /// ISO 挂载守卫：Drop 时卸载。**必须活到应用映像结束**。
    _guard: Option<IsoMount>,
    /// ISO 挂出来（或用 -letter 指定）的盘符，没挂载时为 None
    mounted: Option<char>,
    /// 找到的装镜像（install.wim / install.esd / *.swm）
    wim: PathBuf,
}

fn resolve_source(
    opt: &InstallOptions,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<Source> {
$src
    Ok(Source {
        _guard: guard,
        mounted: mounted_letter,
        wim,
    })
}

/// 第三阶段：检查映像版本、应用到 VHD 卷、装完立刻做离线瘦身。
/// 返回菜单里要用的系统名（映像名或 `--desc`）。
fn apply_and_slim(
    opt: &InstallOptions,
    w: char,
    wim: &Path,
    log: &mut Vec<String>,
    progress: &mut dyn FnMut(String),
) -> Result<String> {
$apply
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
$boot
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
) -> Result<String> {
$point
    Ok(desc)
}
"@

$out = $head + "`r`n" + ($new -replace "`r?`n", "`r`n") + "`r`n" + $tail
[IO.File]::WriteAllText($p, $out, (New-Object Text.UTF8Encoding($false)))
"已写入，新总行数=" + ([IO.File]::ReadAllLines($p, [Text.Encoding]::UTF8).Count)
