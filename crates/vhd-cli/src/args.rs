//! 命令行解析。
//!
//! 原来用 clap（derive）。一个参数解析库给 vhd1k.exe 贡献了约 330KB 体积——
//! 对一个只有十几个子命令的小工具来说太重了。这里换成手写的表驱动解析：
//! 子命令、参数名、默认值、帮助文本、错误提示与退出码都与 clap 那版逐字节一致
//! （帮助文本直接从旧版输出生成，见 `help.rs`），但不再为「彩色输出、拼写建议、
//! 自动补全」这些用不上的能力付体积。
//!
//! 与 clap 4 对齐的行为：
//! - `-h/--help` 退出码 0；`--version/-V` 输出 `vhd1k <版本>`；
//! - 参数错误一律退出码 2，错误写 stderr，并给 Usage 行；
//! - 支持 `--flag=value`、`--flag value`，`--` 之后全当位置参数；
//! - `bcd --store <STORE>` 是全局参数，出现在 bcd 子树的任何位置都认；
//! - 少了子命令（`vhd1k bcd`）按 clap 的做法把帮助打给 stderr、退出码 2。

use std::collections::HashMap;
use std::path::PathBuf;

use crate::help;
use crate::{BcdCmd, Cmd, FwCmd};

// ---------------- 退出与错误 ----------------

fn die(msg: &str, usage: &str) -> ! {
    crate::ep!("error: {msg}");
    crate::ep!();
    if !usage.is_empty() {
        crate::ep!("Usage: {usage}");
        crate::ep!();
    }
    crate::ep!("For more information, try '--help'.");
    std::process::exit(2);
}

/// 帮助文本走 stdout、退出码 0。
fn show(text: String) -> ! {
    // 帮助/版本也走统一输出：重定向进报告文件时同样是 CRLF、同样按代码页编码
    crate::console_out::out_line(text.trim_end_matches(['\n', '\r']), false);
    std::process::exit(0);
}

/// clap 在「少了子命令」时是把帮助打给 stderr 并退出码 2，照抄。
fn show_to_stderr(text: String) -> ! {
    crate::console_out::out_line(text.trim_end_matches(['\n', '\r']), true);
    std::process::exit(2);
}

fn prog_name() -> String {
    std::env::args()
        .next()
        .map(|a| {
            std::path::Path::new(&a)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(a)
        })
        .unwrap_or_else(|| "vhd1k.exe".to_string())
}

// ---------------- 表驱动解析 ----------------

/// 一个叶子命令的参数表。
struct Leaf {
    /// 报错时展示的用法（带 [OPTIONS]），例如 `create [OPTIONS] <PATH>`
    usage: &'static str,
    /// 缺必填参数时展示的用法（只列必填），例如 `create <PATH>`
    required: &'static str,
    /// 帮助文本（见 help.rs）
    help: &'static str,
    /// 认识的参数：(名字, 取值的占位名)。占位名为 None 表示开关。
    flags: &'static [(&'static str, Option<&'static str>)],
    /// 位置参数名，例如 ["<PATH>"]；以 `...` 结尾表示可重复（`[IDS]...`）
    pos: &'static [&'static str],
}

/// 该命令最多接受几个位置参数：`[IDS]...` 这种不设上限。
fn max_pos(def: &Leaf) -> usize {
    match def.pos.last() {
        Some(last) if last.ends_with("...") => usize::MAX,
        _ => def.pos.len(),
    }
}

/// 解析结果：参数名 -> 取值列表（开关记空串），位置参数按出现顺序。
#[derive(Default)]
struct Raw {
    vals: HashMap<&'static str, Vec<String>>,
    pos: Vec<String>,
}

impl Raw {
    fn has(&self, f: &str) -> bool {
        self.vals.contains_key(f)
    }
    fn one(&self, f: &str) -> Option<String> {
        self.vals.get(f).and_then(|v| v.last().cloned())
    }
    fn all(&self, f: &str) -> Vec<String> {
        self.vals.get(f).cloned().unwrap_or_default()
    }
}

fn split_flag(tok: &str) -> Option<(&str, Option<&str>)> {
    if !tok.starts_with("--") || tok == "--" {
        return None;
    }
    match tok.find('=') {
        Some(i) => Some((&tok[..i], Some(&tok[i + 1..]))),
        None => Some((tok, None)),
    }
}

/// 认不出的参数。clap 会补一句 `-- tok` 的提示，并且长参数报错只列必填用法。
fn unexpected(tok: &str, prog: &str, def: &Leaf) -> ! {
    crate::ep!("error: unexpected argument '{tok}' found");
    crate::ep!();
    crate::ep!("  tip: to pass '{tok}' as a value, use '-- {tok}'");
    crate::ep!();
    let usage = if tok.starts_with("--") {
        def.required
    } else {
        def.usage
    };
    crate::ep!("Usage: {prog} {usage}");
    crate::ep!();
    crate::ep!("For more information, try '--help'.");
    std::process::exit(2);
}

fn parse_leaf(prog: &str, argv: Vec<String>, def: &Leaf) -> Raw {
    let mut raw = Raw::default();
    let mut it = argv.into_iter();
    let mut flags_done = false;
    while let Some(tok) = it.next() {
        if !flags_done && tok == "--" {
            flags_done = true;
            continue;
        }
        if !flags_done {
            if tok == "-h" || tok == "--help" {
                show(help::emit(prog, def.help));
            }
            if let Some((name, inline)) = split_flag(&tok) {
                let Some((flag, val_name)) = def.flags.iter().find(|(f, _)| *f == name).copied()
                else {
                    unexpected(&tok, prog, def);
                };
                let value = match (val_name, inline) {
                    (None, None) => String::new(),
                    (None, Some(_)) => die(
                        &format!("unexpected value for '{flag}' found"),
                        &format!("{prog} {}", def.usage),
                    ),
                    (Some(_), Some(v)) => v.to_string(),
                    (Some(vn), None) => match it.next() {
                        Some(v) => v,
                        None => die(
                            &format!(
                                "a value is required for '{flag} <{vn}>' but none was supplied"
                            ),
                            "",
                        ),
                    },
                };
                raw.vals.entry(flag).or_default().push(value);
                continue;
            }
            if tok.starts_with('-') && tok.len() > 1 {
                unexpected(&tok, prog, def);
            }
        }
        raw.pos.push(tok);
    }
    if raw.pos.len() > max_pos(def) {
        die(
            &format!("unexpected argument '{}' found", raw.pos[max_pos(def)]),
            &format!("{prog} {}", def.usage),
        );
    }
    raw
}

/// 取全部位置参数，缺一个就把缺的都列出来（clap 是一次列全）。
fn pos_all(raw: &Raw, def: &Leaf, prog: &str) -> Vec<String> {
    if raw.pos.len() < def.pos.len() {
        let mut msg = String::from("the following required arguments were not provided:");
        for p in &def.pos[raw.pos.len()..] {
            msg.push_str("\n  ");
            msg.push_str(p);
        }
        crate::ep!("error: {msg}");
        crate::ep!();
        crate::ep!("Usage: {prog} {}", def.required);
        crate::ep!();
        crate::ep!("For more information, try '--help'.");
        std::process::exit(2);
    }
    raw.pos.clone()
}

fn num<T>(raw: &str, flag: &str, val: &str) -> T
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match raw.parse::<T>() {
        Ok(v) => v,
        Err(e) => die(&format!("invalid value '{raw}' for '{flag} <{val}>': {e}"), ""),
    }
}

fn to_char(raw: &str, label: &str) -> char {
    match raw.parse::<char>() {
        Ok(c) => c,
        Err(e) => die(&format!("invalid value '{raw}' for '{label}': {e}"), ""),
    }
}

// ---------------- 入口 ----------------

pub fn parse() -> Cmd {
    let prog = prog_name();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(first) = argv.first().cloned() else {
        // 一个参数都没有：clap 把帮助打给 stderr、退出码 2
        show_to_stderr(help::emit(&prog, help::ROOT));
    };
    match first.as_str() {
        "-h" | "--help" => show(help::emit(&prog, help::ROOT)),
        "-V" | "--version" => show(format!("vhd1k {}\n", env!("CARGO_PKG_VERSION"))),
        "help" => {
            let rest = &argv[1..];
            let text = match rest.first().map(|s| s.as_str()) {
                None => help::ROOT,
                Some("create") => help::CREATE,
                Some("diff") => help::DIFF,
                Some("merge") => help::MERGE,
                Some("info") => help::INFO,
                Some("attach") => help::ATTACH,
                Some("detach") => help::DETACH,
                Some("compact") => help::COMPACT,
                Some("tune") => help::TUNE,
                Some("expand-guard") => help::EXPAND_GUARD,
                Some("bcd") => match rest.get(1).map(|s| s.as_str()) {
                    Some("add") => help::BCD_ADD,
                    Some("fw") => match rest.get(2).map(|s| s.as_str()) {
                        Some("list") => help::FW_LIST,
                        Some("order") => help::FW_ORDER,
                        Some("next") => help::FW_NEXT,
                        Some("del") => help::FW_DEL,
                        Some("nvram") => help::FW_NVRAM,
                        _ => help::FW,
                    },
                    _ => help::BCD,
                },
                Some("repair") => help::REPAIR,
                Some("install") => help::INSTALL,
                Some("pagefile") => help::PAGEFILE,
                Some("check") => help::CHECK,
                Some(other) => die(
                    &format!("unrecognized subcommand '{other}'"),
                    &format!("{prog} <COMMAND>"),
                ),
            };
            show(help::emit(&prog, text))
        }
        _ => {}
    }
    let rest = argv[1..].to_vec();
    match first.as_str() {
        "create" => cmd_create(&prog, rest),
        "diff" => cmd_diff(&prog, rest),
        "merge" => cmd_merge(&prog, rest),
        "info" => cmd_info(&prog, rest),
        "attach" => cmd_attach(&prog, rest),
        "detach" => cmd_detach(&prog, rest),
        "compact" => cmd_compact(&prog, rest),
        "tune" => cmd_tune(&prog, rest),
        "expand-guard" => cmd_expand(&prog, rest),
        "bcd" => cmd_bcd(&prog, rest),
        "repair" => cmd_repair(&prog, rest),
        "install" => cmd_install(&prog, rest),
        "pagefile" => cmd_pagefile(&prog, rest),
        "check" => cmd_check(&prog, rest),
        other => die(
            &format!("unrecognized subcommand '{other}'"),
            &format!("{prog} <COMMAND>"),
        ),
    }
}

// ---------------- 顶层子命令 ----------------

fn cmd_create(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "create [OPTIONS] <PATH>",
        required: "create <PATH>",
        help: help::CREATE,
        flags: &[
            ("--size-gb", Some("SIZE_GB")),
            ("--fixed", None),
            ("--letter", Some("LETTER")),
            ("--label", Some("LABEL")),
            ("--no-partition", None),
        ],
        pos: &["<PATH>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Create {
        path: PathBuf::from(&p[0]),
        size_gb: raw
            .one("--size-gb")
            .map(|v| num(&v, "--size-gb", "SIZE_GB"))
            .unwrap_or(40),
        fixed: raw.has("--fixed"),
        letter: raw.one("--letter").map(|v| to_char(&v, "--letter <LETTER>")),
        label: raw.one("--label").unwrap_or_else(|| "VHDSYS".to_string()),
        no_partition: raw.has("--no-partition"),
    }
}

fn cmd_diff(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "diff [OPTIONS] <PARENT>",
        required: "diff <PARENT>",
        help: help::DIFF,
        flags: &[("--child", Some("CHILD")), ("--letter", Some("LETTER"))],
        pos: &["<PARENT>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Diff {
        parent: PathBuf::from(&p[0]),
        child: raw.one("--child").map(PathBuf::from),
        letter: raw.one("--letter").map(|v| to_char(&v, "--letter <LETTER>")),
    }
}

fn cmd_merge(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "merge [OPTIONS] <CHILD>",
        required: "merge <CHILD>",
        help: help::MERGE,
        flags: &[("--depth", Some("DEPTH"))],
        pos: &["<CHILD>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Merge {
        child: PathBuf::from(&p[0]),
        depth: raw
            .one("--depth")
            .map(|v| num(&v, "--depth", "DEPTH"))
            .unwrap_or(1),
    }
}

fn cmd_info(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "info <PATH>",
        required: "info <PATH>",
        help: help::INFO,
        flags: &[],
        pos: &["<PATH>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Info {
        path: PathBuf::from(&p[0]),
    }
}

fn cmd_attach(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "attach [OPTIONS] <PATH>",
        required: "attach <PATH>",
        help: help::ATTACH,
        flags: &[("--ro", None), ("--letter", Some("LETTER"))],
        pos: &["<PATH>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Attach {
        path: PathBuf::from(&p[0]),
        ro: raw.has("--ro"),
        letter: raw.one("--letter").map(|v| to_char(&v, "--letter <LETTER>")),
    }
}

fn cmd_detach(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "detach <PATH>",
        required: "detach <PATH>",
        help: help::DETACH,
        flags: &[],
        pos: &["<PATH>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Detach {
        path: PathBuf::from(&p[0]),
    }
}

fn cmd_compact(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "compact [OPTIONS] <PATH>",
        required: "compact <PATH>",
        help: help::COMPACT,
        flags: &[("--quiet", None)],
        pos: &["<PATH>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Compact {
        path: PathBuf::from(&p[0]),
        quiet: raw.has("--quiet"),
    }
}

fn cmd_tune(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "tune <LETTER>",
        required: "tune <LETTER>",
        help: help::TUNE,
        flags: &[],
        pos: &["<LETTER>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Tune {
        letter: to_char(&p[0], "<LETTER>"),
    }
}

fn cmd_expand(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "expand-guard [ACTION]",
        required: "expand-guard [ACTION]",
        help: help::EXPAND_GUARD,
        flags: &[],
        pos: &["[ACTION]"],
    };
    let raw = parse_leaf(prog, argv, &def);
    Cmd::ExpandGuard {
        action: raw
            .pos
            .first()
            .cloned()
            .unwrap_or_else(|| "status".to_string()),
    }
}

fn cmd_repair(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "repair [OPTIONS]",
        required: "repair [OPTIONS]",
        help: help::REPAIR,
        flags: &[
            ("--scan", None),
            ("--windows", Some("盘符")),
            ("--esp", Some("盘符")),
            ("--bios", None),
            ("--auto-esp", None),
            ("--add-vhdx", None),
            ("--vhd-dir", Some("VHD_DIR")),
        ],
        pos: &[],
    };
    let raw = parse_leaf(prog, argv, &def);
    Cmd::Repair {
        scan: raw.has("--scan"),
        windows: raw.one("--windows").map(|v| to_char(&v, "--windows <盘符>")),
        esp: raw.one("--esp").map(|v| to_char(&v, "--esp <盘符>")),
        auto_esp: raw.has("--auto-esp"),
        bios: raw.has("--bios"),
        add_vhdx: raw.has("--add-vhdx"),
        vhd_dir: raw.all("--vhd-dir"),
    }
}

fn cmd_install(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "install [OPTIONS] --source <SOURCE>",
        required: "install --source <SOURCE>",
        help: help::INSTALL,
        flags: &[
            ("--vhd", Some("VHD")),
            ("--letter", Some("盘符")),
            ("--source", Some("SOURCE")),
            ("--index", Some("INDEX")),
            ("--list", None),
            ("--esp", Some("盘符")),
            ("--bios", None),
            ("--desc", Some("DESC")),
            ("--no-tune", None),
            ("--no-win7fix", None),
        ],
        pos: &[],
    };
    let raw = parse_leaf(prog, argv, &def);
    let Some(source) = raw.one("--source") else {
        die(
            "the following required arguments were not provided:\n  --source <SOURCE>",
            &format!("{prog} install --source <SOURCE>"),
        );
    };
    Cmd::Install {
        vhd: raw.one("--vhd").map(PathBuf::from),
        letter: raw.one("--letter").map(|v| to_char(&v, "--letter <盘符>")),
        source: PathBuf::from(source),
        index: raw
            .one("--index")
            .map(|v| num(&v, "--index", "INDEX"))
            .unwrap_or(1),
        list: raw.has("--list"),
        esp: raw.one("--esp").map(|v| to_char(&v, "--esp <盘符>")),
        bios: raw.has("--bios"),
        desc: raw.one("--desc"),
        no_tune: raw.has("--no-tune"),
        no_win7fix: raw.has("--no-win7fix"),
    }
}

fn cmd_pagefile(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "pagefile [OPTIONS]",
        required: "pagefile [OPTIONS]",
        help: help::PAGEFILE,
        flags: &[
            ("--to", Some("盘符")),
            ("--init", Some("INIT")),
            ("--max", Some("MAX")),
            ("--keep-dump", None),
            ("--offline", Some("盘符或Windows目录")),
        ],
        pos: &[],
    };
    let raw = parse_leaf(prog, argv, &def);
    Cmd::Pagefile {
        to: raw.one("--to").map(|v| to_char(&v, "--to <盘符>")),
        init: raw.one("--init").map(|v| num(&v, "--init", "INIT")),
        max: raw.one("--max").map(|v| num(&v, "--max", "MAX")),
        keep_dump: raw.has("--keep-dump"),
        offline: raw.one("--offline"),
    }
}

fn cmd_check(prog: &str, argv: Vec<String>) -> Cmd {
    let def = Leaf {
        usage: "check [OPTIONS] <PATH>",
        required: "check <PATH>",
        help: help::CHECK,
        flags: &[("--size-gb", Some("SIZE_GB"))],
        pos: &["<PATH>"],
    };
    let raw = parse_leaf(prog, argv, &def);
    let p = pos_all(&raw, &def, prog);
    Cmd::Check {
        path: PathBuf::from(&p[0]),
        size_gb: raw
            .one("--size-gb")
            .map(|v| num(&v, "--size-gb", "SIZE_GB"))
            .unwrap_or(40),
    }
}

// ---------------- bcd ----------------

/// 把 bcd 子树里的全局参数 `--store` 摘出来（clap 的 global 参数可以在任意层级出现）。
fn strip_store(argv: Vec<String>) -> (Option<PathBuf>, Vec<String>) {
    let mut store = None;
    let mut out = Vec::new();
    let mut it = argv.into_iter();
    while let Some(tok) = it.next() {
        if let Some((name, inline)) = split_flag(&tok) {
            if name == "--store" {
                let v = match inline {
                    Some(v) => v.to_string(),
                    None => match it.next() {
                        Some(v) => v,
                        None => die(
                            "a value is required for '--store <STORE>' but none was supplied",
                            "",
                        ),
                    },
                };
                store = Some(PathBuf::from(v));
                continue;
            }
        }
        out.push(tok);
    }
    (store, out)
}

fn cmd_bcd(prog: &str, argv: Vec<String>) -> Cmd {
    let (store, rest) = strip_store(argv);
    let Some(name) = rest.first().cloned() else {
        show_to_stderr(help::emit(prog, help::BCD));
    };
    let tail = rest[1..].to_vec();
    let sub = match name.as_str() {
        "-h" | "--help" => show(help::emit(prog, help::BCD)),
        "list" => {
            let def = Leaf {
                usage: "bcd list [OPTIONS]",
                required: "bcd list [OPTIONS]",
                help: help::BCD_LIST,
                flags: &[],
                pos: &[],
            };
            let _ = parse_leaf(prog, tail, &def);
            BcdCmd::List
        }
        "add" => {
            let def = Leaf {
                usage: "bcd add [OPTIONS] <VHD>",
                required: "bcd add <VHD>",
                help: help::BCD_ADD,
                flags: &[("--desc", Some("DESC")), ("--efi", None)],
                pos: &["<VHD>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Add {
                vhd: PathBuf::from(&p[0]),
                desc: raw.one("--desc"),
                efi: raw.has("--efi"),
            }
        }
        "remove" => {
            let def = Leaf {
                usage: "bcd remove [--force] <ID>",
                required: "bcd remove [--force] <ID>",
                help: help::BCD_REMOVE,
                flags: &[("--force", None)],
                pos: &["<ID>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Remove {
                id: p[0].clone(),
                force: raw.has("--force"),
            }
        }
        "backup" => {
            let def = Leaf {
                usage: "bcd backup [OPTIONS]",
                required: "bcd backup [OPTIONS]",
                help: help::BCD_BACKUP,
                flags: &[("--dir", Some("DIR"))],
                pos: &[],
            };
            let raw = parse_leaf(prog, tail, &def);
            BcdCmd::Backup {
                dir: PathBuf::from(
                    raw.one("--dir")
                        .unwrap_or_else(|| "D:\\DoubaoWork\\vhd-onekey-rs\\bcd-backup".to_string()),
                ),
            }
        }
        "restore" => {
            let def = Leaf {
                usage: "bcd restore <FILE>",
                required: "bcd restore <FILE>",
                help: help::BCD_RESTORE,
                flags: &[],
                pos: &["<FILE>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Restore {
                file: PathBuf::from(&p[0]),
            }
        }
        "show" => {
            let def = Leaf {
                usage: "bcd show [OPTIONS]",
                required: "bcd show [OPTIONS]",
                help: help::BCD_SHOW,
                flags: &[("--all", None)],
                pos: &[],
            };
            let raw = parse_leaf(prog, tail, &def);
            BcdCmd::Show {
                all: raw.has("--all"),
            }
        }
        "set" => {
            let def = Leaf {
                usage: "bcd set <ID> <KEY> <VALUE>",
                required: "bcd set <ID> <KEY> <VALUE>",
                help: help::BCD_SET,
                flags: &[],
                pos: &["<ID>", "<KEY>", "<VALUE>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Set {
                id: p[0].clone(),
                key: p[1].clone(),
                value: p[2].clone(),
            }
        }
        "del" => {
            let def = Leaf {
                usage: "bcd del <ID> <KEY>",
                required: "bcd del <ID> <KEY>",
                help: help::BCD_DEL,
                flags: &[],
                pos: &["<ID>", "<KEY>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Del {
                id: p[0].clone(),
                key: p[1].clone(),
            }
        }
        "default" => {
            let def = Leaf {
                usage: "bcd default <ID>",
                required: "bcd default <ID>",
                help: help::BCD_DEFAULT,
                flags: &[],
                pos: &["<ID>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Default { id: p[0].clone() }
        }
        "timeout" => {
            let def = Leaf {
                usage: "bcd timeout <SECS>",
                required: "bcd timeout <SECS>",
                help: help::BCD_TIMEOUT,
                flags: &[],
                pos: &["<SECS>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            BcdCmd::Timeout {
                secs: num(&p[0], "<SECS>", "SECS"),
            }
        }
        "order" => {
            let def = Leaf {
                usage: "bcd order [OPTIONS] [IDS]...",
                required: "bcd order [IDS]...",
                help: help::BCD_ORDER,
                flags: &[],
                pos: &["[IDS]..."],
            };
            let raw = parse_leaf(prog, tail, &def);
            BcdCmd::Order { ids: raw.pos }
        }
        "dedup" => {
            let def = Leaf {
                usage: "bcd dedup [OPTIONS]",
                required: "bcd dedup [OPTIONS]",
                help: help::BCD_DEDUP,
                flags: &[],
                pos: &[],
            };
            let _ = parse_leaf(prog, tail, &def);
            BcdCmd::Dedup
        }
        "health" => {
            let def = Leaf {
                usage: "bcd health [OPTIONS]",
                required: "bcd health [OPTIONS]",
                help: help::BCD_HEALTH,
                flags: &[("--fix", None)],
                pos: &[],
            };
            let raw = parse_leaf(prog, tail, &def);
            BcdCmd::Health {
                fix: raw.has("--fix"),
            }
        }
        "fw" => cmd_fw(prog, tail),
        other => die(
            &format!("unrecognized subcommand '{other}'"),
            &format!("{prog} bcd [OPTIONS] <COMMAND>"),
        ),
    };
    Cmd::Bcd { store, sub }
}

fn cmd_fw(prog: &str, argv: Vec<String>) -> BcdCmd {
    let Some(name) = argv.first().cloned() else {
        show_to_stderr(help::emit(prog, help::FW));
    };
    let tail = argv[1..].to_vec();
    let sub = match name.as_str() {
        "-h" | "--help" => show(help::emit(prog, help::FW)),
        "list" => {
            let def = Leaf {
                usage: "bcd fw list [OPTIONS]",
                required: "bcd fw list [OPTIONS]",
                help: help::FW_LIST,
                flags: &[],
                pos: &[],
            };
            let _ = parse_leaf(prog, tail, &def);
            FwCmd::List
        }
        "order" => {
            let def = Leaf {
                usage: "bcd fw order [OPTIONS] [IDS]...",
                required: "bcd fw order [IDS]...",
                help: help::FW_ORDER,
                flags: &[],
                pos: &["[IDS]..."],
            };
            let raw = parse_leaf(prog, tail, &def);
            FwCmd::Order { ids: raw.pos }
        }
        "next" => {
            let def = Leaf {
                usage: "bcd fw next <ID>",
                required: "bcd fw next <ID>",
                help: help::FW_NEXT,
                flags: &[],
                pos: &["<ID>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            FwCmd::Next { id: p[0].clone() }
        }
        "del" => {
            let def = Leaf {
                usage: "bcd fw del [--force] <ID>",
                required: "bcd fw del [--force] <ID>",
                help: help::FW_DEL,
                flags: &[("--force", None)],
                pos: &["<ID>"],
            };
            let raw = parse_leaf(prog, tail, &def);
            let p = pos_all(&raw, &def, prog);
            FwCmd::Del {
                id: p[0].clone(),
                force: raw.has("--force"),
            }
        }
        "nvram" => {
            let def = Leaf {
                usage: "bcd fw nvram [OPTIONS]",
                required: "bcd fw nvram [OPTIONS]",
                help: help::FW_NVRAM,
                flags: &[],
                pos: &[],
            };
            let _ = parse_leaf(prog, tail, &def);
            FwCmd::Nvram
        }
        other => die(
            &format!("unrecognized subcommand '{other}'"),
            &format!("{prog} bcd fw [OPTIONS] <COMMAND>"),
        ),
    };
    BcdCmd::Fw { sub }
}
