# v0.5.0 · 一键把 Windows 装进 VHD

时间：2026-12-15　版本：0.4.2 → 0.5.0

## 需求

创建磁盘功能里增加「一键装系统到刚创建的 VHD」。

## 入口

- GUI：创建磁盘页 → 第二张卡片「一键安装 Windows 到该磁盘」
- CLI：`vhd1k.exe install`（`--list` 只列版本）

## 流程（`crates/vhd-bcd/src/install.rs`）

| 步骤 | 实现 | 关键点 |
|---|---|---|
| 1 挂载源 | `Mount-DiskImage`（PowerShell） | 返回盘符；`IsoMount` 守卫 Drop 时自动卸载，任何提前返回都不会漏卸盘符 |
| 2 找映像 | `find_image_file` | `sources\install.wim` / `.esd` / `.swm`；也接受直接给 wim 或含 sources 的目录 |
| 3 列版本 | `dism /English /Get-WimInfo` + `parse_wim_info` | 中英文键名（索引/Index、名称/Name、描述/Description）都认 |
| 4 应用 | `dism /Apply-Image /Index /ApplyDir` | 逐块读 stdout，`\r` 切进度行，按 10% 粒度回调给日志 |
| 5 写引导 | `bcdboot W:\Windows /s <ESP> /f UEFI|BIOS` | 复用 `repair_boot` |
| 6 指向 VHD | `point_to_vhd` + `set_description` | bcdboot 写的是 `partition=W:`，卸载 VHD 即失效，必须改成 `vhd=[C:]\...` |
| 7 清理 | 删掉仍指向 `partition=W:` 的临时条目 | 避免菜单里多一条进不去的项 |

## 安全与前置检查

- 拒绝装进当前运行的系统盘（比较 `SystemDrive`）。
- 目标卷必须是 NTFS；可用空间 < 12 GB 直接拒绝（建议 ≥ 25 GB）。
- VHD 没挂上会自动 `attach`（不用先去「挂载与空间」页折腾）。
- VHD 里已有 Windows 时只警告，不阻止（覆盖升级场景）。
- ISO 全部走 RAII 守卫，成功/失败/异常返回都会卸载。
- BCD 存储：先探 ESP 上的 `\EFI\Microsoft\Boot\BCD`，用盘符打不开（常见于它就是当前活动存储）就退回当前系统存储，并在日志说明。

## 已知限制

- 只认微软原版 install.wim/esd，Ghost/GHO 不支持。
- 应用映像 20~40 分钟，进度只在日志里按 10% 报，没有独立进度条。
- 分卷 install.swm 只取第一段（跨段合并未实现，遇到会在 dism 阶段报错）。
- BIOS 模式写引导依赖活动分区，双系统/多 ESP 机器建议显式 `--esp`。
- 未在真实机器上跑完整安装流程（本机 agent 会话非提权，`create_disk`/`bcdboot`/`dism /Apply-Image` 都无法执行）；已验证：ISO 挂载+卸载、映像查找失败路径、版本解析单测。

## 验证记录

- `cargo build --release` 通过；`cargo test -p vhd-bcd` 11 项通过（新增 `wim_info_en` / `wim_info_zh` / `percent_parse`）。
- `vhd1k.exe install --list --source dist\vhd1k-tools-v26.iso`：正确挂载 → 报「找不到 sources\install.wim」→ ISO 自动卸载（`Attached=False` 已核对）。
- GUI 软件渲染实测：创建磁盘页第二张卡片排版正常，版本号 0.5.0，按钮禁用态（未读版本）符合预期。
- 自校验：vhd1k-gui.exe `3b2652f4…c79e63`、vhd1k.exe `267564da…a78a789` 复核通过。

## 产物

- `D:\VHDXTool_v0.5.0_x64.zip`（11,330,645 B）
  SHA-256 `54571A2B91DFEA5CDF964B7986F061814363251CE03FA9EE755DC40A52C94F82`
- 桌面与 `D:\VHD_OneKey\` 各一份同哈希副本。
- `dist\isotools\`：vhd1k.exe 858,112 B / vhd1k-gui.exe 5,507,584 B / opengl32.dll / 使用说明.txt（已加 0.5.0 章节）