//! 各命令的帮助文本。
//!
//! 这些字符串与 clap 版逐字节一致（从旧版本的 --help 输出直接生成），
//! 只把程序名 hd1k.exe 换成实际运行时名字。改文案改这里就行。

/// 把文本里的程序名换成实际名字。
pub fn emit(prog: &str, body: &'static str) -> String {
    if prog == "vhd1k.exe" {
        body.to_string()
    } else {
        body.replace("vhd1k.exe", prog)
    }
}

/// root_help
pub const ROOT: &str = r#"VHD(X) Tool —— VHD/VHDX 磁盘与引导工具（作者 yfg001-123）

Usage: vhd1k.exe <COMMAND>

Commands:
  create        创建 VHD/VHDX，可选建分区、格式化、分配盘符
  diff          创建差分（子）磁盘
  merge         合并差分盘到父盘
  info          读文件头：格式（VHD/VHDX）、类型（固定/动态/差分）、差分父盘
  attach        挂载
  detach        卸载
  compact       压缩动态盘占用的物理空间（先 defrag /X 效果更好）
  tune          装完系统后一键瘦身：关休眠、限页面文件、关系统还原、关预留存储
  expand-guard  控制“挂载动态盘时是否撑满到最大容量”（FsDepends\\Parameters\\VirtualDiskExpandOnMount）
  bcd           BCD 启动项
  repair        自动修复 Win10/Win11 引导（bcdboot），并可把 VHDX 批量加入引导菜单
  install       一键把 Windows（ISO 或 install.wim/esd）装进已创建好的 VHD
  pagefile      页面文件（pagefile.sys）：查看当前配置，或整体挪到别的盘（默认建议 D 盘）
  check         只做前置检查（NTFS、剩余空间、权限）
  help          Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
"#;

/// create
pub const CREATE: &str = r#"创建 VHD/VHDX，可选建分区、格式化、分配盘符

Usage: vhd1k.exe create [OPTIONS] <PATH>

Arguments:
  <PATH>  目标文件，例如 D:\vhd\win11.vhdx

Options:
      --size-gb <SIZE_GB>  容量（GB） [default: 40]
      --fixed              固定大小（默认动态扩展）
      --letter <LETTER>    分配盘符，例如 W
      --label <LABEL>      卷标 [default: VHDSYS]
      --no-partition       只建文件，不建分区/格式化
  -h, --help               Print help
"#;

/// diff
pub const DIFF: &str = r#"创建差分（子）磁盘

Usage: vhd1k.exe diff [OPTIONS] <PARENT>

Arguments:
  <PARENT>  父盘

Options:
      --child <CHILD>    子盘（默认自动生成 _V1、_V2…）
      --letter <LETTER>  分配盘符
  -h, --help             Print help
"#;

/// merge
pub const MERGE: &str = r#"合并差分盘到父盘

Usage: vhd1k.exe merge [OPTIONS] <CHILD>

Arguments:
  <CHILD>  

Options:
      --depth <DEPTH>  [default: 1]
  -h, --help           Print help
"#;

/// info
pub const INFO: &str = r#"读文件头：格式（VHD/VHDX）、类型（固定/动态/差分）、差分父盘

Usage: vhd1k.exe info <PATH>

Arguments:
  <PATH>  

Options:
  -h, --help  Print help
"#;

/// attach
pub const ATTACH: &str = r#"挂载

Usage: vhd1k.exe attach [OPTIONS] <PATH>

Arguments:
  <PATH>  

Options:
      --ro               
      --letter <LETTER>  
  -h, --help             Print help
"#;

/// detach
pub const DETACH: &str = r#"卸载

Usage: vhd1k.exe detach <PATH>

Arguments:
  <PATH>  

Options:
  -h, --help  Print help
"#;

/// compact
pub const COMPACT: &str = r#"压缩动态盘占用的物理空间（先 defrag /X 效果更好）

Usage: vhd1k.exe compact [OPTIONS] <PATH>

Arguments:
  <PATH>  

Options:
      --quiet  压缩后在 guest 里立即执行 defrag /X 的动作不做，这里只打印建议
  -h, --help   Print help
"#;

/// tune
pub const TUNE: &str = r#"装完系统后一键瘦身：关休眠、限页面文件、关系统还原、关预留存储

Usage: vhd1k.exe tune <LETTER>

Arguments:
  <LETTER>  **当前运行系统的系统盘符**（必须是 %SystemDrive%，例如 C）。在线瘦身改的是
            当前系统的注册表与电源设置，传别的盘符会被拒绝；要给别的系统瘦身请先进那个
            系统再运行，或用 install 时的离线瘦身。

页面文件：与离线瘦身同一口径，优先放到非系统卷（优先 D:，其次是第一个放得下的固定盘），
          没有可用的非系统卷时才留在系统卷，并在日志里明确告警。

Options:
  -h, --help  Print help
"#;

/// expandguard
pub const EXPAND_GUARD: &str = r#"控制“挂载动态盘时是否撑满到最大容量”（FsDepends\\Parameters\\VirtualDiskExpandOnMount）

Usage: vhd1k.exe expand-guard [ACTION]

Arguments:
  [ACTION]  off = 禁止撑满，写 4（推荐）；on = 恢复撑满；status = 只看当前状态 [default: status]

Options:
  -h, --help  Print help
"#;

/// bcd
pub const BCD: &str = r#"BCD 启动项

Usage: vhd1k.exe bcd [OPTIONS] <COMMAND>

Commands:
  list     列出启动项
  add      添加 VHD 启动项
  remove   删除启动项
  backup   导出 BCD 备份
  restore  从备份还原 BCD
  show     显示全部条目及其元素（bcdedit /enum /v 的结构化视图）
  set      改某个条目的元素：bcd show 里看到的键都能改
  del      删掉某个条目的元素
  default  设默认启动项
  timeout  设启动菜单超时（秒）
  order    按给定顺序重写启动菜单
  dedup    清理指向同一个 VHD 的重复引导（默认项优先保留）
  health   体检所有 VHD 启动项：设备指向、加载器与固件是否匹配、差分链是否有效
  fw       UEFI 固件启动序列：list / order / next / del
  help     Print this message or the help of the given subcommand(s)

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_list
pub const BCD_LIST: &str = r#"列出启动项

Usage: vhd1k.exe bcd list [OPTIONS]

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_add
pub const BCD_ADD: &str = r#"添加 VHD 启动项

Usage: vhd1k.exe bcd add [OPTIONS] <VHD>

Arguments:
  <VHD>  

Options:
      --desc <DESC>    菜单显示名
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
      --efi            UEFI（写 winload.efi）
  -h, --help           Print help
"#;

/// bcd_remove
pub const BCD_REMOVE: &str = r#"删除启动项

Usage: vhd1k.exe bcd remove [OPTIONS] <ID>

Arguments:
  <ID>  

Options:
      --force          跳过交互确认（脚本/无人值守时必须显式给，否则默认取消）
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_backup
pub const BCD_BACKUP: &str = r#"导出 BCD 备份

Usage: vhd1k.exe bcd backup [OPTIONS]

Options:
      --dir <DIR>      [default: D:\DoubaoWork\vhd-onekey-rs\bcd-backup]
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_restore
pub const BCD_RESTORE: &str = r#"从备份还原 BCD

Usage: vhd1k.exe bcd restore [OPTIONS] <FILE>

Arguments:
  <FILE>  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_show
pub const BCD_SHOW: &str = r#"显示全部条目及其元素（bcdedit /enum /v 的结构化视图）

Usage: vhd1k.exe bcd show [OPTIONS]

Options:
      --all            连继承对象一起显示
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_set
pub const BCD_SET: &str = r#"改某个条目的元素：bcd show 里看到的键都能改

Usage: vhd1k.exe bcd set [OPTIONS] <ID> <KEY> <VALUE>

Arguments:
  <ID>     
  <KEY>    
  <VALUE>  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_del
pub const BCD_DEL: &str = r#"删掉某个条目的元素

Usage: vhd1k.exe bcd del [OPTIONS] <ID> <KEY>

Arguments:
  <ID>   
  <KEY>  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_default
pub const BCD_DEFAULT: &str = r#"设默认启动项

Usage: vhd1k.exe bcd default [OPTIONS] <ID>

Arguments:
  <ID>  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_timeout
pub const BCD_TIMEOUT: &str = r#"设启动菜单超时（秒）

Usage: vhd1k.exe bcd timeout [OPTIONS] <SECS>

Arguments:
  <SECS>  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_order
pub const BCD_ORDER: &str = r#"按给定顺序重写启动菜单

Usage: vhd1k.exe bcd order [OPTIONS] [IDS]...

Arguments:
  [IDS]...  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_dedup
pub const BCD_DEDUP: &str = r#"清理指向同一个 VHD 的重复引导（默认项优先保留）

Usage: vhd1k.exe bcd dedup [OPTIONS]

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_health
pub const BCD_HEALTH: &str = r#"体检所有 VHD 启动项：设备指向、加载器与固件是否匹配、差分链是否有效

Usage: vhd1k.exe bcd health [OPTIONS]

Options:
      --fix            顺手把加载器路径改成与固件匹配（只改 path，不动 device/osdevice）
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// bcd_fw
pub const FW: &str = r#"UEFI 固件启动序列：list / order / next / del

Usage: vhd1k.exe bcd fw [OPTIONS] <COMMAND>

Commands:
  list   列出固件启动项
  order  重写固件启动顺序：fw order {a} {b} {c}
  next   指定下一次启动该项
  del    删除固件启动项
  nvram  直接读 NVRAM 的 Boot####（给出启动文件、分区、有效/隐藏；需要管理员）
  help   Print this message or the help of the given subcommand(s)

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// fw_list
pub const FW_LIST: &str = r#"列出固件启动项

Usage: vhd1k.exe bcd fw list [OPTIONS]

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// fw_order
pub const FW_ORDER: &str = r#"重写固件启动顺序：fw order {a} {b} {c}

Usage: vhd1k.exe bcd fw order [OPTIONS] [IDS]...

Arguments:
  [IDS]...  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// fw_next
pub const FW_NEXT: &str = r#"指定下一次启动该项

Usage: vhd1k.exe bcd fw next [OPTIONS] <ID>

Arguments:
  <ID>  

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// fw_del
pub const FW_DEL: &str = r#"删除固件启动项

Usage: vhd1k.exe bcd fw del [OPTIONS] <ID>

Arguments:
  <ID>  

Options:
      --force          跳过交互确认（脚本/无人值守时必须显式给，否则默认取消）
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// fw_nvram
pub const FW_NVRAM: &str = r#"直接读 NVRAM 的 Boot####（给出启动文件、分区、有效/隐藏；需要管理员）

Usage: vhd1k.exe bcd fw nvram [OPTIONS]

Options:
      --store <STORE>  指定 BCD 存储文件，例如 D:\Boot\BCD 或 S:\EFI\Microsoft\Boot\BCD。 WinPE 环境下必须给（或用默认的自动探测）。
  -h, --help           Print help
"#;

/// repair
pub const REPAIR: &str = r#"自动修复 Win10/Win11 引导（bcdboot），并可把 VHDX 批量加入引导菜单

Usage: vhd1k.exe repair [OPTIONS]

Options:
      --scan               只扫描：列出所有 Windows 安装与 ESP，不做任何修改
      --windows <盘符>       要修复的系统所在盘符，例如 C
      --esp <盘符>           目标分区盘符（UEFI 的 ESP，例如 S）
      --bios               按 BIOS/MBR 模式修（默认跟随当前固件类型）
      --auto-esp           找不到 ESP 时自动给它分配盘符（FAT32 + System 分区）
      --add-vhdx           修完后把扫描到的 VHDX 全部加入引导菜单
      --vhd-dir <VHD_DIR>  额外的 VHD 目录（默认扫描每个盘的 \vhd）
  -h, --help               Print help
"#;

/// install
pub const INSTALL: &str = r#"一键把 Windows（ISO 或 install.wim/esd）装进已创建好的 VHD

Usage: vhd1k.exe install [OPTIONS] --source <SOURCE>

Options:
      --vhd <VHD>        目标 VHD 文件（只是 --list 时可以省略）
      --letter <盘符>      VHD 当前挂载到的盘符，例如 W
      --source <SOURCE>  安装源：ISO 文件，或 install.wim / install.esd，或含 sources 的目录
      --index <INDEX>    版本索引（先用 --list 看有哪些） [default: 1]
      --list             只列出安装源里的版本，不动磁盘
      --esp <盘符>         ESP 盘符（UEFI 用；默认自动找并挂载）
      --bios             按 BIOS/MBR 写引导
      --desc <DESC>      启动菜单里的描述
      --no-tune          装完不做离线瘦身（关休眠/限制页面文件等）
      --no-win7fix       不做 Win7 宿主引导兼容（默认做；宿主是 Win7 6.1 时，从新装系统
                         补齐 bootmgr/bootvhd.dll/字体/mui，修复“菜单看不到 VHDX”“中文变问号”）
  -h, --help             Print help
"#;

/// pagefile
pub const PAGEFILE: &str = r#"页面文件（pagefile.sys）：查看当前配置，或整体挪到别的盘（默认建议 D 盘）

Usage: vhd1k.exe pagefile [OPTIONS]

Options:
      --to <盘符>      目标盘符，例如 D
      --init <INIT>  初始大小 MB（默认按内存自动算）
      --max <MAX>    最大大小 MB（默认初始值的两倍）
      --keep-dump    系统盘另留 800MB 小页面文件（要内核崩溃转储才需要）
      --offline <盘符或Windows目录>
                     读另一个系统的设置（挂载它的 SYSTEM 注册表离线读），
                     可写 D / D: / D:\Windows；PE 里不带它也会自动读目标系统
  -h, --help         Print help
"#;

/// check
pub const CHECK: &str = r#"只做前置检查（NTFS、剩余空间、权限）

Usage: vhd1k.exe check [OPTIONS] <PATH>

Arguments:
  <PATH>  

Options:
      --size-gb <SIZE_GB>  [default: 40]
  -h, --help               Print help
"#;
