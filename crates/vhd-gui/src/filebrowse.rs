//! 内置文件浏览器。
//!
//! 为什么需要它：本工具的主界面是自绘窗口（`soft.rs`），文件选择原本走 `rfd`
//! （Windows 的 IFileOpenDialog）。绝大多数 WinPE 带 shell 组件，系统对话框能正常弹；
//! 但极少数精简 PE 把 shell 组件裁掉了，`rfd` 会立刻返回空——用户看到的就是
//! “点了浏览…没反应”。这里用 egui 自己画一个够用的文件浏览器顶上，
//! 只依赖 `std::fs`，任何 PE 都能用。

use eframe::egui;
use std::path::{Path, PathBuf};

/// 浏览器这一次的结论。
pub enum Action {
    /// 还在浏览
    None,
    /// 用户取消
    Cancel,
    /// 选定了
    Chosen(PathBuf),
}

pub struct Browser {
    pub title: String,
    /// 允许的扩展名（小写、不含点）。空表示不过滤。
    pub exts: Vec<String>,
    /// 要不要在底部给一个文件名输入框（保存对话框）。
    pub save_name: Option<String>,
    pub dir: PathBuf,
    sel: Option<PathBuf>,
    drives: Vec<PathBuf>,
    /// 读目录失败的原因
    err: Option<String>,
    /// 操作提示（点「确定」没结果之类），与读目录错误分开，免得被下一帧清掉
    tip: Option<String>,
    /// 目录内容缓存：(哪个目录, 子目录, 文件)。避免每帧都去读盘
    cache: Option<(PathBuf, Vec<PathBuf>, Vec<PathBuf>)>,
}

impl Browser {
    /// `start` 给不出合法目录时回落到第一个可用盘符。
    pub fn new(title: &str, exts: &[&str], save_name: Option<&str>, start: Option<&str>) -> Self {
        let drives = list_drives();
        let start_dir = start
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| drives.first().cloned())
            .unwrap_or_else(|| PathBuf::from("C:\\"));
        Self {
            title: title.to_string(),
            exts: exts.iter().map(|e| e.to_ascii_lowercase()).collect(),
            save_name: save_name.map(|s| s.to_string()),
            dir: start_dir,
            sel: None,
            drives,
            err: None,
            tip: None,
            cache: None,
        }
    }

    /// 只在目录变了或显式要求时读盘，其余帧用缓存。
    fn load(&mut self, force: bool) {
        let fresh = !force && self.cache.as_ref().is_some_and(|(d, _, _)| d == &self.dir);
        if fresh {
            return;
        }
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        dirs.push(p);
                    } else if self.accept(&p) {
                        files.push(p);
                    }
                }
                self.err = None;
            }
            Err(e) => self.err = Some(format!("读不到这个目录：{e}")),
        }
        dirs.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        files.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        self.cache = Some((self.dir.clone(), dirs, files));
    }

    fn go(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.sel = None;
        self.tip = None;
    }

    fn accept(&self, p: &Path) -> bool {
        if self.exts.is_empty() {
            return true;
        }
        match p.extension() {
            Some(e) => {
                let e = e.to_string_lossy().to_ascii_lowercase();
                self.exts.contains(&e)
            }
            None => false,
        }
    }

    /// 每帧调用；返回本帧的结论。
    pub fn show(&mut self, ui: &mut egui::Ui) -> Action {
        let mut action = Action::None;

        // ---- 盘符 ----
        ui.horizontal_wrapped(|ui| {
            let mut go: Option<PathBuf> = None;
            for d in &self.drives {
                let label = d.display().to_string();
                let here = self.dir.starts_with(d);
                if ui.selectable_label(here, label).clicked() {
                    go = Some(d.clone());
                }
            }
            if let Some(d) = go {
                self.go(d);
            }
        });
        ui.add_space(4.0);

        // ---- 当前目录 ----
        let mut go_up = None;
        let mut refresh = false;
        ui.horizontal(|ui| {
            if ui.button("上一级").clicked() {
                if let Some(p) = self.dir.parent() {
                    go_up = Some(p.to_path_buf());
                }
            }
            if ui.button("刷新").clicked() {
                refresh = true;
            }
        });
        if let Some(p) = go_up {
            self.go(p);
        }
        // 路径单独一行并自动省略，长路径不会把窗口撑宽
        ui.add(
            egui::Label::new(
                egui::RichText::new(self.dir.display().to_string())
                    .size(12.0)
                    .color(egui::Color32::from_rgb(0x44, 0x44, 0x44)),
            )
            .truncate(),
        );
        ui.add_space(4.0);

        // ---- 条目列表（读盘结果缓存在 self.cache，只有换目录或点「刷新」才重读） ----
        self.load(refresh);
        let (dirs, files) = match self.cache.as_ref() {
            Some((_, d, f)) => (d.clone(), f.clone()),
            None => (Vec::new(), Vec::new()),
        };

        let mut next_dir: Option<PathBuf> = None;
        egui::ScrollArea::vertical()
            .id_salt(self.dir.display().to_string())
            .max_height(300.0)
            .show(ui, |ui| {
                for d in &dirs {
                    // 不用 emoji/箭头：精简 PE 的字体常缺这些字形，会显示成“?”
                    let name = egui::RichText::new(format!("{}\\", file_label(d)))
                        .color(egui::Color32::from_rgb(0x1D, 0x4E, 0x89));
                    // 文件夹一步进入：软渲染/精简 PE 下双击判定不稳，单击更可靠，
                    // 想退回来点「上一级」即可
                    let r = ui.selectable_label(false, name).on_hover_text("点一下进入");
                    if r.clicked() {
                        next_dir = Some(d.clone());
                    }
                }
                for f in &files {
                    let name = egui::RichText::new(file_label(f))
                        .color(egui::Color32::from_rgb(0x22, 0x22, 0x22));
                    let selected = self.sel.as_deref() == Some(f.as_path());
                    let r = ui.selectable_label(selected, name);
                    if r.clicked() {
                        self.sel = Some(f.clone());
                        self.tip = None;
                        if let Some(n) = f.file_name() {
                            if let Some(sn) = self.save_name.as_mut() {
                                *sn = n.to_string_lossy().to_string();
                            }
                        }
                    }
                    if r.double_clicked() {
                        action = Action::Chosen(f.clone());
                    }
                }
                if dirs.is_empty() && files.is_empty() {
                    let tip = if self.exts.is_empty() {
                        "（这个目录是空的）".to_string()
                    } else {
                        format!("（这里没有 {} 文件，点盘符换个位置）", self.exts.join(" / "))
                    };
                    ui.label(
                        egui::RichText::new(tip)
                            .size(12.0)
                            .color(egui::Color32::from_rgb(0x88, 0x88, 0x88)),
                    );
                } else if !self.exts.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("只列出 {}", self.exts.join(" / ")))
                            .size(11.0)
                            .color(egui::Color32::from_rgb(0x88, 0x88, 0x88)),
                    );
                }
            });

        if let Some(d) = next_dir {
            self.go(d);
        }

        if let Some(e) = &self.err {
            ui.label(
                egui::RichText::new(e)
                    .size(12.0)
                    .color(egui::Color32::from_rgb(0xB4, 0x1C, 0x1C)),
            );
        }

        // ---- 文件名 + 按钮 ----
        if let Some(name) = self.save_name.as_mut() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("文件名");
                ui.add_sized(
                    [380.0, 28.0],
                    egui::TextEdit::singleline(name).margin(egui::Margin::symmetric(6, 4)),
                );
            });
        }
        if let Some(t) = &self.tip {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t.as_str())
                        .size(12.0)
                        .color(egui::Color32::from_rgb(0xB0, 0x5A, 0x00)),
                )
                .truncate(),
            );
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("确定").clicked() {
                match self.pick_result() {
                    Some(p) => action = Action::Chosen(p),
                    None => {
                        self.tip = Some(self.why_not().to_string());
                        ui.ctx().request_repaint();
                    }
                }
            }
            if ui.button("取消").clicked() {
                action = Action::Cancel;
            }
            if let Some(p) = &self.sel {
                ui.label(
                    egui::RichText::new(format!("已选：{}", file_label(p)))
                        .size(11.5)
                        .color(egui::Color32::from_rgb(0x66, 0x66, 0x66)),
                );
            }
        });

        action
    }

    /// 点「确定」时算出最终路径：文件名优先，其次选中的条目。
    fn pick_result(&self) -> Option<PathBuf> {
        if let Some(name) = &self.save_name {
            let name = name.trim();
            if !name.is_empty() {
                // 允许直接粘一整个路径（PE 里用户常常手里就有完整路径）
                if name.contains('\\') || name.contains('/') || name.contains(':') {
                    return Some(PathBuf::from(name));
                }
                return Some(self.dir.join(name));
            }
        }
        if let Some(p) = &self.sel {
            if p.is_dir() {
                return None;
            }
            return Some(p.clone());
        }
        None
    }

    /// 点「确定」没结果时说清楚原因，别让用户以为按钮坏了。
    fn why_not(&self) -> &'static str {
        if let Some(p) = &self.sel {
            if p.is_dir() {
                return "选中的是文件夹：点一下文件夹就进去了";
            }
        }
        "还没选文件：点一下文件名（保存时也可以直接在「文件名」里输入）"
    }
}

fn file_label(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| p.display().to_string())
}

/// 枚举存在的盘符：A: 到 Z: 逐个试读，读得到就算有。
fn list_drives() -> Vec<PathBuf> {
    let mut v = Vec::new();
    for c in b'A'..=b'Z' {
        let p = PathBuf::from(format!("{}:\\", c as char));
        if std::fs::read_dir(&p).is_ok() {
            v.push(p);
        }
    }
    if v.is_empty() {
        v.push(PathBuf::from("C:\\"));
    }
    v
}
#[cfg(test)]
mod tests {
    use super::*;

    fn b(save: Option<&str>, start: Option<&str>) -> Browser {
        Browser::new("测试", &["vhdx", "vhd"], save, start)
    }

    #[test]
    fn 扩展名过滤不区分大小写() {
        let x = b(None, None);
        assert!(x.accept(Path::new("D:\\a\\win.VHDX")));
        assert!(x.accept(Path::new("D:\\a\\win.vhd")));
        assert!(!x.accept(Path::new("D:\\a\\note.txt")));
        assert!(!x.accept(Path::new("D:\\a\\noext")));
    }

    #[test]
    fn 不过滤时全部都收() {
        let mut x = b(None, None);
        x.exts.clear();
        assert!(x.accept(Path::new("D:\\a\\note.txt")));
    }

    #[test]
    fn 保存模式拼当前目录() {
        let mut x = b(Some("child.vhdx"), None);
        x.dir = PathBuf::from("D:\\vhd");
        assert_eq!(x.pick_result(), Some(PathBuf::from("D:\\vhd\\child.vhdx")));
    }

    #[test]
    fn 保存模式接受整条路径() {
        let mut x = b(Some("E:\\vm\\new.vhdx"), None);
        x.dir = PathBuf::from("D:\\vhd");
        assert_eq!(x.pick_result(), Some(PathBuf::from("E:\\vm\\new.vhdx")));
    }

    #[test]
    fn 没选文件时给出原因() {
        let x = b(None, None);
        assert_eq!(x.pick_result(), None);
        assert!(!x.why_not().is_empty());
    }

    #[test]
    fn 盘符表不为空() {
        assert!(!list_drives().is_empty());
    }
}