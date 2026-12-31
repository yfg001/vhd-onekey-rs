# vhd1k —— VHD/VHDX 一键工具（Rust 复刻版）

复刻对象：`VHD_OneKey_beta2.exe`（Windows VHD Onekey 2013，作者 liangjiang，32 位加壳 C++）。
目标不是逐字节兼容，而是**把它的四个功能重做一遍，并补上它 2013 年的技术欠账**：UEFI/GPT、差分链管理、事务化回滚、CLI 可脚本化、装 Windows 到 VHD、引导修复与体检。

当前版本：**0.6.57**（可执行文件 `vhd1k.exe` / `vhd1k-gui.exe`，作者署名 yfg001-123）。

## 目录结构

```
vhd-onekey-rs/
├─ crates/
│  ├─ vhd-core/   建盘/挂载/差分/合并/瘦身/页文件 + Win32 封装（diskpart 引擎 + virtdisk API）
│  ├─ vhd-bcd/    BCD 读写（bcdedit 封装 + 离线 BCD 重建 + 装系统编排 install()）
│  ├─ vhd-cli/    命令行 vhd1k
│  └─ vhd-gui/    egui 图形界面 vhd1k-gui（左侧 7 个页面）
├─ dist/          出包目录（isotools / verify-iso / zip / iso）
├─ docs/          00~85 号开发与评审文档（50 是交接总览，最新一版改动看 85）
├─ res/           版本资源（UTF-8 带 BOM）+ 图标
└─ tools/         build-iso.ps1 / mark-integrity.ps1 / sign.ps1 / vm-mailbox.ps1
```

## 环境

- Windows 10/11（WinPE 10 也能跑 GUI，走软件光栅兜底）；Rust 1.75+（本机装 `D:\AI\rust`）
- 编译需要 MSVC 生成工具（本机 `D:\AI\VS2022`）+ Windows SDK
- 运行需要**管理员权限**（创建/挂载磁盘、改 BCD）

## 编译

```powershell
$env:CARGO_HOME='D:\AI\rust\cargo'; $env:RUSTUP_HOME='D:\AI\rust\rustup'
cd D:\DoubaoWork\vhd-onekey-rs
cargo build --release --workspace
cargo test  --release --workspace
# 产物：target\release\vhd1k.exe、vhd1k-gui.exe
```

## 用法

```powershell
vhd1k check D:\vhd\win11.vhdx --size-gb 40          # 前置检查（NTFS、空间、权限）
vhd1k create D:\vhd\win11.vhdx --size-gb 40 --letter W
vhd1k diff D:\vhd\win11.vhdx                        # 差分盘（子盘自动命名 _V1）
vhd1k merge D:\vhd\win11_V1.vhdx --depth 1
vhd1k attach D:\vhd\win11.vhdx --letter W
vhd1k detach D:\vhd\win11.vhdx

vhd1k install --vhd D:\vhd\win11.vhdx --letter W --source D:\Win11.iso --index 3
vhd1k install --list --source D:\Win11.iso          # 列 ISO/目录里的映像版本

vhd1k bcd list / backup / add / remove / health / dedup
vhd1k repair --esp S:                               # 重建引导（BIOS 时 --esp 是活动分区）
vhd1k pagefile --to D                                # 页面文件挪盘（大小按内存算）
```

完整命令行参数见 `docs\文档备份\20261223-080351_说明文档精简前\CLI使用说明.txt`，或直接 `vhd1k --help`。

## 安全约定

1. 任何 BCD 写操作前先自动备份一份到 `bcd-backup\`（离线存储直接按字节复制）；
2. 加启动项失败会立刻删掉半成品条目；
3. 不放行非 NTFS 分区、空间不足（< 10 GB）的目标卷；卷容量与 VHD 虚拟大小对不上直接拒绝；
4. **受保护盘符不写不删**：默认 = 系统盘 + `F`（本机约定，脚本与命令都排除）；建盘、差分、体检、瘦身、
   页面文件目标盘统一按这张表拦。要改表用环境变量 `VHD1K_PROTECT_DRIVES`（例如 `VHD1K_PROTECT_DRIVES=G`，
   一旦设置就完全替代默认值）；0.6.35 起代码与这条约定一致（此前 README 写了、代码里已去掉 F 排除）；
5. 破坏性操作要二次确认：CLI `bcd remove` / `bcd fw del` 默认询问（不给 `--force` 时回车即取消），GUI 删条目/删固件项前弹「是/否」；
6. 装系统前会扫可移动介质上的引导文件，提示先拔 U 盘。

## 当前进度

| 能力 | 状态 |
| --- | --- |
| 创建 VHD/VHDX（动态/固定）+ 建分区/格式化/分配盘符 | 已实现（diskpart 引擎，盘符占用提前拦） |
| 挂载 / 分离 / 压缩 / 瘦身（在线与离线） | 已实现 |
| 差分盘创建、差分链体检、合并 | 已实现（创建后可按需自动接管引导） |
| 应用 WIM/ESD 装 Windows 到 VHD | 已实现（dism，含空间门槛、装完防占满、首次启动回写菜单） |
| 挂 ISO 读安装源 | 已实现（原生 VirtDisk API，**不依赖 PowerShell**，精简 PE 可用） |
| UEFI / GPT 启动项（含 NVRAM 启动顺序） | 已实现（UEFI 写 winload.efi，BIOS 写 winload.exe） |
| 引导修复 / 体检 / 重复项清理 | 已实现（bcdboot 重建 + 回读校验 + 体检只报真问题） |
| 页面文件按内存 0.5~1.5 倍（>16 GB 上限=内存） | 已实现（在线与离线同一套算法） |
| 失败事务回滚（自动清理半成品 VHD） | 部分（BCD 已做，磁盘待做） |
| 安装 Linux 到 VHD（0.7.0.0 线） | 只规划，未开工（见 `docs\34`） |

## 许可证

本项目采用 [MIT 许可证](LICENSE)，可自由使用、修改与再分发，请保留版权与许可声明。