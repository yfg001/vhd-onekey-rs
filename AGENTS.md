# AGENTS.md — vhd1k（VHD(X) Tool）协作指令

本文件供所有 AI 编码代理与新会话在本仓库工作时自动加载。只写每次任务都该遵守的事实与红线；
版本流水、函数级细节去 `docs/` 查，不要在这里堆历史。

- 项目：Rust + egui 的 VHD/VHDX 工具（CLI `vhd1k.exe`、GUI `vhd1k-gui.exe`），复刻并现代化旧版 VHD_OneKey。
- 仓库根：`D:\DoubaoWork\vhd-onekey-rs`。
- 当前版本以 `res\vhdxtool.rc` 与 `Cargo.toml` 的 `[workspace.package]` 为准（2026-12-23 起为 **0.6.57**）；`README.md` 顶部版本号已与之同步，改版本时两处一起改。

## 1. 环境与常用命令

- Windows + MSVC；Rust 在 `D:\AI\rust`（`CARGO_HOME=D:\AI\rust\cargo`、`RUSTUP_HOME=D:\AI\rust\rustup`），生成工具在 `D:\AI\VS2022`。
- 编译/测试（在仓库根执行）：

```powershell
$env:CARGO_HOME='D:\AI\rust\cargo'; $env:RUSTUP_HOME='D:\AI\rust\rustup'
cargo build --release --workspace
cargo test  --release --workspace
cargo clippy --release --workspace --all-targets -- -D warnings
```

- 产物：`target\release\vhd1k.exe`、`vhd1k-gui.exe`，再同步到 `dist\isotools\` 与 `dist\verify-iso\`。
- **静态 CRT 是发布硬要求**：根 `.cargo/config.toml` 已对 msvc 目标开 `+crt-static`。cargo 只按当前工作目录向上发现该配置，
  用 `cargo --manifest-path` 在仓库外构建会漏掉它，产物在干净系统报 `0xC0000135 (STATUS_DLL_NOT_FOUND)`。
  发布前用 `python tools\pe_imports.py <exe>`（或 `dist\vmlogs\pe-imports.py`）确认导入表无 `VCRUNTIME140.dll`、`api-ms-win-crt-*`。
- 打验证 ISO **必须用 Windows PowerShell 5.1**（`powershell.exe`）；pwsh 7 下 IMAPI 互操作会报 CS9191：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\build-iso.ps1 `
  -Source dist\verify-iso -Out dist\vhd1k-verify-vX.Y.Z.iso -Label VHD1Kxx
```

## 2. 编码与文件编码

- 与用户交流、提交说明、文档一律中文（代码标识符与原文引用除外），风格专业简洁。
- `.ps1`（要在 PowerShell 5.1 跑的）存 **UTF-8 带 BOM**，否则中文注释按 GBK 解析报错。
- 含中文路径的 `.cmd` 存 **UTF-8 无 BOM** 且代码页 `chcp 65001`；传统启动器 `.bat` 用 GBK + `chcp 936` + CRLF。
- `res\vhdxtool.rc` 用 UTF-8 BOM；版本号需在 rc 与代码版本处**手动同步 bump**。
- 脚本兼容 PowerShell 5.1；除非明确只在 pwsh 7 跑，否则不用 `&&`、三元、`??` 等新语法。

## 3. 发布纪律

- 每版只出**一个 zip + 一个验证 ISO**，桌面默认只放 zip；不要恢复 tools/verify 双 ISO 旧形态。
- zip 根目录平铺运行文件，排除 `*.log`；记录 zip/ISO 字节数与 SHA256，回填 `docs/` 与论坛稿。
- `dist\*.iso` 被 `.gitignore` 忽略（ISO 不进 git）；exe、zip、文本与脚本按仓库既有惯例提交。
- 更新记录从简、使用者视角，只写可感知变化，不堆函数名/GUID/测试数/审查号；旧全文带日期归档到 `docs/`。
- 发布前跑全量测试 + clippy；交付前做代码审查与多轮验证，打包前清空测试日志。
- 删除/覆盖用户文件前先确认；清理旧发布包前核对哈希，并保证可从 `dist\` 或 git 历史恢复。

## 4. 安全红线（优先级高于历史文档）

- **F 盘**：不读、不写、不清理，脚本与命令默认排除 F 盘，除非用户当次明确授权。代码侧受保护盘默认为“系统盘 + F”，
  可用 `VHD1K_PROTECT_DRIVES` 覆盖（覆盖后完全替代默认值）。
- **`D:\VHD_OneKey\` 不是本仓库/本项目目录**（是另一套旧工具的分发目录）。未经用户当次明确确认，
  不得写入、删除、清理或“同步”任何产物到这里。2026-12-23 之前文档里“已复制到 `D:\VHD_OneKey`”的记录均为历史动作，不构成现行授权。
- 破坏性操作（删 BCD 条目、删固件项、合并/覆盖磁盘、删用户数据）必须有二次确认或 `--force`；BCD 写前先备份。
- 保留用户原文件；批量改动、迁移、归档默认带时间戳另存，不直接覆盖。

## 5. 代码地图与易踩坑

- `crates/vhd-core/src/win.rs`：卷/分区 IOCTL。查物理盘号必须对 `\\.\X:` **卷设备句柄**发
  `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`；对 `X:\` 目录根或分区句柄发会失败（err=3/87）。
  入口见 `volume_device_name`、`partition_info`、`volume_root`。
- `crates/vhd-bcd/src/lib.rs`：BCD 封装、离线 store 探测、`cross_disk_boot_hint`/`cross_disk_hint_text`/
  `bcd_store_disk_numbers`/`system_disk_numbers`。离线 `/store` 里没有 `{current}` 运行时别名，复制启动项要选真实加载器条目。
- `crates/vhd-cli/src/main.rs`：`bcd add` 分支。**“启动项已存在”会在跨盘提示之前提前 return**，
  因此重复 add 不再出现异盘提示；验证提示必须用全新 BCD 副本/新 VHD 的首次成功新增。
- `install.rs`：BCD store 三级选择 `--esp` → 实时系统存储 → 离线 `\Boot\BCD`；匹配 bcdboot 条目按 `vhd=` 键，不能只按 `partition=`。
- 盘符/磁盘号不要凭记忆假设（VHD 原生启动时 `C:` 可能是 VHD 映射盘）；以当次 `Get-Partition`/`diskpart` 实测为准。
- Hyper-V 一代（BIOS/Gen1）第二块数据盘挂 SCSI 可能在早期引导不可达，改 IDE 恢复；UEFI 二代的 `bcd add` 需 `--efi`。
- 经 UU 远程在 VM/PE 粘贴多行脚本易丢换行、把 CR 变成 `M`、被 `#` 注释吞命令或工作目录退回 system32；
  复测优先用短的单行命令，先显式 `Set-Location`，日志重定向到文件后离线读取，不要依赖长 EncodedCommand 粘贴。

## 6. 文档与接手顺序

新会话先读：

1. `docs\30_待办清单.md` — 未完成/待实测项（文件较长，按版本定位最新段落）。
2. `docs\85_跨盘提示卷句柄盘号探测缺陷_2026-12-23.md` — 0.6.57 根因、静态 CRT 构建坑、VM 异盘/同盘 GUID、GUI 边界。
3. `docs\84_0.6.56_待人工验证清单_按开机批次_2026-12-23.md` — 尚未跑完的人工/VM 批次。
4. `README.md` — 功能与 CLI 概览（注意版本行可能滞后）。

- GUI 启动管理只能选代码探测到的标准 BCD 存储，**不能在界面里选 `dist\vmlogs` 下的自定义离线 BCD 副本**；离线副本验证走 CLI `--store`。
- 测试现场目录（VM 内 `E:\cross-test`、宿主挂载盘、PC-YF `D:\VHD1K_Verify_*`）保留，删除前需用户确认且确认 VHD 未附加。
- 全局记忆热索引、设备/项目卡与归档统一在私有 git 仓 `D:\DoubaoWork\memory-hub\`（入口 `MEMORY.md`）；
  更早的环境/部署/版本流水见该仓 `archive\`（原文件仍在 `D:\DoubaoWork\20261223之前的长期记忆.md` 与
  `D:\DoubaoWork\01_环境与说明\记忆归档_2026-11-30之前_20261221.md`），需要历史细节时先读归档。
