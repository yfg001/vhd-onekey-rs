# vhd-onekey-rs 代码审查报告

| 项目 | 内容 |
|------|------|
| 仓库 | `D:\DoubaoWork\vhd-onekey-rs` |
| 当前版本 | `0.6.34`（`Cargo.toml` `[workspace.package]`）—— **整改已在 0.6.35 落地，见下表“状态”列** |
| 审查日期 | 2026-12-21 |
| 整改日期 | 2026-12-21（0.6.35，详见 `docs/59_0.6.35_Win7宿主引导兼容与审查整改_2026-12-21.md`） |
| 审查范围 | `crates/vhd-core`、`crates/vhd-bcd`、`crates/vhd-cli`、`crates/vhd-gui` 完整源码，约 1.4 万行 Rust；`docs/` 共 59 篇开发与实测文档 |
| 审查方法 | 静态阅读全部 `.rs` 源码，与 `README.md`、`docs/` 实测记录交叉验证；未运行 `cargo test`（涉及真磁盘/真 BCD/真 NVRAM，不适合 CI 自动跑） |

---

## 1. 项目架构简述

四个 crate 职责划分清晰，分层符合 `README` 与 `docs/00` 所述设计：

| Crate | 职责 |
|-------|------|
| `vhd-core` | 磁盘生命周期：`create_disk` / `create_diff` / `merge` / `attach` / `detach` / `compact` / `tune` / `tune_offline` / `vhd_info` / `chain_problems`；Win32 薄封装（`diskpart` 子进程、卷信息、固件类型、GPT 分区表、UEFI 固件变量、VirtDisk ISO 挂载）；自带 SHA-256 程序完整性校验 |
| `vhd-bcd` | BCD 读写：`bcdedit` 包装、离线/当前存储探测与备份、启动项增删改查、`add_vhd_entry` / `adopt_child_entry` / `health_check` / `repair_boot` / `install()` 装系统编排；NVRAM `BootOrder/Boot####/BootNext` 直读直写 |
| `vhd-cli` | 命令行入口 `vhd1k`；手写表驱动参数解析（未用 clap，为省体积）；控制台代码页转码输出 |
| `vhd-gui` | egui 图形界面 `vhd1k-gui`（6 个 Tab）；全部耗时操作后台线程 + mpsc 回传；绘制函数严禁起进程；含纯软件 GDI 渲染兜底（`soft.rs`）和内置文件浏览器（`filebrowse.rs`） |

技术约定（从代码注释与文档提炼）：仅按**文件路径**操作，绝不按磁盘号；不提供整盘格式化；BCD 写操作前先备份，失败自动清理半成品条目；运行需要管理员权限，`is_admin()` 走 `TokenElevation` 而非 `IsUserAnAdmin()`。

---

## 2. 代码亮点与优良实践

以下是审查中认可的做法，可作为后续重构的参考基准：

1. **现场教训沉淀充分**。大量防御性代码标注 `2026-12-17 14:13 现场`、`v12/v13 逐版修掉的坑`，来自真实 VM 实测而非推演。例如盘符冲突早拦、`volume_too_small` 512 MB 容差、离线 hive 必须带 `ControlSet00N`、注册表键名混淆存储。
2. **编码处理扎实**。diskpart stdin 按 OEM 代码页（936）编码；子进程输出按“先 UTF-8 → 再枚举 OEMCP/ACP/936/437 打分”解码；GUI 日志按 UTF-16LE+BOM 写；CLI 输出按控制台代码页转码，CRLF 统一。
3. **差分链保护严密**。`parent_of_some_child` / `parents_with_children` 四级路径匹配（完整路径 → 去盘符 → 文件名+目录名 → 文件名唯一，歧义则不认）；`add_vhd_entry` 拒绝把父盘加入菜单；`set_default` 拒绝把父盘设默认；差分建完自动 `adopt_child_entry` 把引导改到子盘。这是工具最容易毁数据的环节，防护最充分。
4. **BCD 编辑安全**。`set_element` 写 `device/osdevice` 前自动 `strip_locate`，避免固化 `locate=custom:1` 这类污染值；`set_default` 前用 `/enum all` 确认条目真存在，避免给已删 GUID 设默认污染 `displayorder`；`in_display_order` 把 `{current}` 等别名按“已在菜单”处理。
5. **故障可诊断**。`health_check` / `repair` 回读校验（`verify_vhd_entry` 检查 device/osdevice 是否真指向目标 VHD，path 是否与固件匹配）；`bcdboot` 失败返回原文；界面上 `bad_entries` 红条标出“进了就 0xc000000f”的鬼条目。
6. **PE 友好**。无 PowerShell 也能挂 ISO（VirtDisk API）；无 shell/COM 时自动退内置文件浏览器；无图形栈时软件渲染兜底；日志/错误日志多路径兜底落盘。
7. **单元测试较全**。`vhd-core` 有 VHDX 合成探测、控制集路径、reg_get 回读、页面文件区间测试；`vhd-bcd` 有 BCD 中英文解析、ESP 卷号挑选、重复项去重、EFI_LOAD_OPTION 解析测试；GUI 有日志 CRLF/裸 CR 规整、错误日志上下文测试。

---

## 3. 发现的问题与风险

问题按优先级分为 **P0（阻断/高风险，建议立即改）**、**P1（重要，建议本轮改善）**、**P2（中等，建议跟进）**、**P3（建议，可选）**。

每个问题均给出：ID、标题、等级、问题描述、涉及位置、风险后果、改善建议、验收标准。

### P0：破坏性操作缺乏二次确认

| ID | R-01 |
|----|------|
| **等级** | P0 |
| **标题** | BCD / 固件条目删除与父盘条目清理无二次确认 |
| **问题描述** | `bcd::delete_entry`（带 `/f`）、`bcd::fw_delete`（直接删 NVRAM 变量）、`adopt_child_entry`（差分建完后删除指向父盘的启动项）、GUI 里的“删掉这条父盘引导项”一键删除，均无二次确认。误操作可能删除本机唯一可引导条目，导致系统无法启动。 |
| **涉及位置** | `crates/vhd-bcd/src/lib.rs`：`delete_entry`（约 L1761）、`fw_delete`（约 L1890）、`adopt_child_entry`（约 L1008）；`crates/vhd-gui/src/main.rs`：体检页删除链接（约 L2342）、引导修复页删除无效启动项（约 L1485）、BCD 编辑器删除（约 L2859） |
| **风险后果** | 用户在“启动管理”或“引导修复”页误点删除，可能删掉当前系统启动条目或 NVRAM 启动项，重启后进不了系统。 |
| **改善建议** | 在 CLI/GUI 的关键删除路径前增加二次确认：CLI 支持 `--force` 跳过确认（脚本场景）；GUI 复用已有 `ask_yes_no()` 弹 MessageBox，用户取消则中止并记日志。`adopt_child_entry` 删除父盘条目前应先提示“父盘条目将被删除，是否继续”。 |
| **验收标准** | 1. CLI 执行 `bcd remove` / `bcd fw del` 不加 `--force` 时，交互式终端提示并等待确认；加 `--force` 直接执行。<br>2. GUI 点删除任何 BCD/固件条目，先弹确认框，取消后条目未变、日志有“已取消”记录。<br>3. `adopt_child_entry` 删除父盘条目前，日志输出确认提示并仅在用户同意（或 CLI `--force`）下执行。 |

| ID | R-02 |
|----|------|
| **等级** | P0 |
| **标题** | `tune_offline` 直接修改离线系统注册表 hive，失败策略过宽松 |
| **问题描述** | `tune_offline` 会 `reg load` 目标系统的 `SYSTEM`/`SOFTWARE` hive，写入 `VirtualDiskExpandOnMount=4`、`PagingFiles`、`CrashDumpEnabled=0`、`HibernateEnabled=0`、`DisableSR=1`、`ShippedWithReserves=0`，并删除 `hiberfil.sys/pagefile.sys/swapfile.sys`。失败只告警不中断；`if failed.len() >= 5` 才返回 `Err`，意味着 4 项失败仍返回 `Ok`。若目标卷选错或 hive 损坏，可能让离线系统无法启动。 |
| **涉及位置** | `crates/vhd-core/src/lib.rs`：`tune_offline`（约 L643）、`pagefile_span`（约 L778）、`pagefile_spec`（约 L800）；`crates/vhd-bcd/src/install.rs`：`install()` 调用 `tune_offline`（约 L709，`opt.tune` 默认 true） |
| **风险后果** | 装系统流程默认开启离线瘦身，若 VHD 盘符或目标系统判错，离线系统的页面文件/休眠/系统还原设置被错误改写，首次启动可能蓝屏或进不了桌面。 |
| **改善建议** | 1. `tune_offline` 执行前输出将修改的键列表与目标卷信息，CLI/GUI 增加确认入口（非脚本默认确认，脚本可用 `--force` 跳过）。<br>2. 收紧失败策略：页面文件、休眠/快速启动等关键项失败应上报，不应只累计到 `failed` 列表且阈值设为 5。<br>3. 在日志中明确记录“已修改离线 hive：SYSTEM / SOFTWARE”，便于事后排查。 |
| **验收标准** | 1. `tune_offline` 在写入任何离线 hive 前，日志先打印目标卷根路径与计划修改的键名列表。<br>2. CLI `tune` / GUI 装完系统瘦身，非 `--force` 场景下要求用户确认。<br>3. 关键项（页面文件、休眠）失败时，`tune_offline` 返回 `Err` 而非静默吞掉。 |

| ID | R-03 |
|----|------|
| **等级** | P0 |
| **标题** | “不碰 F 盘”保护机制已从代码移除，但文档仍宣称 |
| **问题描述** | `docs/02` 记载：v21 起已从 `existing_drives()` 去掉 F 盘排除；`README` 安全约定第 4 条仍写“不放行 F 盘（本机约定，脚本与命令都排除）”。代码与文档不一致，且没有可配置的保护盘符列表。若用户宿主系统就在 F 盘 VHDX 内（`docs/00` 风险登记提到的场景），误操作风险高。 |
| **涉及位置** | `README.md` 第 64 行；`crates/vhd-bcd/src/lib.rs` `existing_drives()`（约 L2118）；`crates/vhd-core/src/lib.rs` `pagefile_target`（约 L808）；`crates/vhd-gui/src/main.rs` 页面文件默认目标盘（约 L299） |
| **风险后果** | 用户依据 README 认为 F 盘受保护，实际代码不再排除，可能在 F 盘上执行破坏性操作（页面文件迁移、瘦身、BCD 写入等）。 |
| **改善建议** | 1. 恢复可配置的“保护盘符”机制，默认包含当前系统盘（`SystemDrive`）及可配置的额外盘符（如 F）。<br>2. 在破坏性操作入口（`tune`、`pagefile --to`、`create`、`install`）校验目标盘符不在保护列表内，否则拒绝并给出明确提示。<br>3. 更新 README，说明保护盘符的默认值与如何覆盖。 |
| **验收标准** | 1. 代码中存在 `protected_letters()` 或等价函数，默认包含 `SystemDrive`。<br>2. `pagefile --to <系统盘>`、`tune <系统盘>`、`install --letter <系统盘>` 被拒绝，并给出“目标是受保护盘符”提示。<br>3. README 与代码行为一致，不再出现“代码未排除但文档声称排除”的矛盾。 |

### P1：重要健壮性问题

| ID | R-04 |
|----|------|
| **等级** | P1 |
| **标题** | `diskpart` 失败判断过度依赖启发式关键字匹配 |
| **问题描述** | `diskpart::run` 的 `looks_failed` 通过子串匹配“遇到错误”、“错误:”、“失败”、“virtual disk service error”、“not found”、“无法”、“0x800”、“error:”来判断失败。有些成功输出可能包含这些词（罕见），会被误判；反之某些真失败若不含这些关键字会被当成成功。未以退出码为主判断。 |
| **涉及位置** | `crates/vhd-core/src/diskpart.rs`：`run`（约 L13）、`looks_failed`（约 L54） |
| **风险后果** | 磁盘操作结果判断不可靠，可能把失败当成成功，导致上层以为建盘/挂载/合并已完成，实际未生效，用户继续操作可能写错数据。 |
| **改善建议** | 1. 以 `out.status.success()` 为主判断；关键字仅作为“退出码为 0 但输出里明显有错误”时的辅助拦截，而非决定性条件。<br>2. 对已知的非失败错误（如 `detach` 时“虚拟磁盘已经分离”）保留白名单处理，其余交给退出码。 |
| **验收标准** | 1. `run()` 首先检查 `out.status.success()`，失败直接返回 `Err`；<br>2. 仅当退出码成功且输出包含明确失败标志时，才附加启发式失败判定；<br>3. `detach` 的“已分离”白名单保持不变。 |

| ID | R-05 |
|----|------|
| **等级** | P1 |
| **标题** | `expand_on_mount` 依赖 `reg.exe` 文本解析，脆弱 |
| **涉及位置** | `crates/vhd-core/src/lib.rs`：`expand_on_mount`（约 L451）、`set_expand_on_mount`（约 L481） |
| **问题描述** | `expand_on_mount` 调用 `reg query` 并解析中文系统 OEM 输出，按 `split_whitespace().last()` 取值。`reg.exe` 输出格式微变（不同 Windows 版本、PE 精简版）会导致解析失败返回 `None`，进而 `tune` 里 `expand_on_mount() != Some(false)` 会重复写注册表。 |
| **风险后果** | 挂载展开策略状态读取不可靠，可能重复写入注册表或误报当前状态。 |
| **改善建议** | 改为直接 Win32 `RegGetValueW` / `RegOpenKeyExW` + `RegQueryValueExW` 读取 `HKLM\SYSTEM\CurrentControlSet\Services\FsDepends\Parameters\VirtualDiskExpandOnMount`，不再依赖 `reg.exe` 文本格式。 |
| **验收标准** | 1. 不再调用 `reg query` 读取 `VirtualDiskExpandOnMount`；<br>2. 在英文、中文、PE 环境下读取结果一致；<br>3. 单元测试覆盖返回 0/1/4/不存在四种情况。 |

| ID | R-06 |
|----|------|
| **等级** | P1 |
| **标题** | `tune()` 关键项失败容忍度过高 |
| **涉及位置** | `crates/vhd-core/src/lib.rs`：`tune`（约 L544），`if failed.len() >= 5`（约 L625） |
| **问题描述** | `tune()` 执行 5 项（关休眠、页面文件、关系统还原、关预留存储、清空回收站），只有全部 5 项失败才返回 `Err`；4 项失败仍返回 `Ok`，日志只打提示。对系统级瘦身操作，容忍度偏高。 |
| **风险后果** | 用户以为瘦身完成，实际多项设置未生效，页面文件仍可能撑满系统盘。 |
| **改善建议** | 将页面文件设置、关闭休眠等关键项失败升级为可配置的“严重告警”或直接返回 `Err`；非关键项（回收站、缩略图）保持当前宽松策略。 |
| **验收标准** | 1. 页面文件、关闭休眠失败时，`tune` 返回 `Err` 并列出失败项；<br>2. 日志明确区分“关键项失败”与“非关键项跳过”。 |

| ID | R-07 |
|----|------|
| **等级** | P1 |
| **标题** | 缺乏集成/契约测试，真磁盘/真 BCD/真 NVRAM 操作无法在 CI 上验证 |
| **涉及位置** | 全部 crate 的 `#[cfg(test)]` 模块；`docs/05` 测试方案为人工 VM 验收 |
| **问题描述** | 现有单元测试多为纯函数/解析逻辑（BCD 文本解析、SHA-256 向量、页面文件区间、重复项去重），不涉及真磁盘、真 BCD 存储、真 NVRAM。`create_disk`、`repair_boot`、`add_vhd_entry` 等核心流程无法在 CI 上回归。 |
| **风险后果** | 对核心破坏性流程的改动缺乏自动化安全网，回归依赖人工 VM 测试，效率低且易遗漏。 |
| **改善建议** | 1. 编写可在非 Windows 或无管理员环境下编译通过的伪造测试（mock `Command::new` 调用，或抽离 `run_tool`/`bcdedit` 接口以便注入伪造）。<br>2. 在 `docs/` 中补充“CI 可执行的子集清单”，明确哪些测试必须人工 VM 跑，哪些可伪造。<br>3. 为 `vhd-bcd` 的 `add_vhd_entry`、`repair_boot` 增加基于伪造 `bcdedit` 输出的逻辑测试（回滚路径、条目去重）。 |
| **验收标准** | 1. `cargo test --workspace` 在无管理员 Windows / Linux 交叉编译环境下能通过所有不依赖真磁盘的测试；<br>2. `docs/` 新增 CI 测试覆盖说明；<br>3. 至少有 3 个基于伪造外部命令输出的集成式测试用例。 |

### P2：中等问题

| ID | R-08 |
|----|------|
| **等级** | P2 |
| **标题** | `mount_iso` 6 秒等盘符可能误报 |
| **涉及位置** | `crates/vhd-core/src/win.rs`：`mount_iso`（约 L1146） |
| **问题描述** | 挂载后最多等 6 秒（24 次 × 250 ms）等卷盘符出现。PE 或负载高时可能超时返回错误，但句柄已 detach，ISO 实际上已挂，后续重复操作可能冲突。 |
| **风险后果** | 用户收到“ISO 挂上了，但 6 秒内没等到它的盘符”错误，实际 ISO 已可用，重复操作可能导致设备忙。 |
| **改善建议** | 超时后不立即报错，而是返回已挂载标志或允许用户手动指定盘符；或将等待时间延长并可配置。 |

| ID | R-09 |
|----|------|
| **等级** | P2 |
| **标题** | `apply_image` 非英文环境下进度解析可能失效 |
| **涉及位置** | `crates/vhd-bcd/src/install.rs`：`apply_image`（约 L333）、`percent_of`（约 L415） |
| **问题描述** | `dism` 加 `/English`，但若进度条格式仍被本地化，`percent_of` 解析可能失效。不影响最终成功/失败，但进度不报，体验下降。 |
| **风险后果** | 长时间操作（20~40 分钟）用户无法得知进度，可能误以为卡死。 |
| **改善建议** | 保留 `/English`；若解析失败，回退到按行输出原文，并在日志中提示“进度解析失败，已切为原文输出”。 |

| ID | R-10 |
|----|------|
| **等级** | P2 |
| **标题** | `obf` 混淆 KEY 改动需整体重编，无版本关联 |
| **涉及位置** | `crates/vhd-core/src/obf.rs`：`KEY = 0x5B`（约 L11） |
| **问题描述** | 单字节异或混淆，KEY 改动会让已编译版本的所有混淆串失效，必须整体重编。二进制里没有 KEY 版本标记，运行时无法自动检测不匹配。 |
| **风险后果** | 部分补丁编译后，混淆字符串无法还原，可能出现莫名其妙的路径/注册表操作失败，且难以定位。 |
| **改善建议** | 在混淆数据中加入 KEY 版本标记，运行时校验；或简化为不混淆核心功能字符串，仅混淆非关键提示文本。 |

### P3：建议（可选）

| ID | R-11 |
|----|------|
| **等级** | P3 |
| **标题** | 部分错误信息可更指向操作步骤 |
| **涉及位置** | `crates/vhd-cli/src/main.rs` 各 `run_*` 函数；`crates/vhd-gui/src/main.rs` 日志 |
| **问题描述** | 部分失败只返回外部命令原文，未给出下一步建议（如“先到挂载/空间卸载占用的盘”已有部分体现，可推广）。 |
| **改善建议** | 为常见失败码（磁盘空间不足、盘符占用、非管理员、非 NTFS）补充标准化的修复建议文本。 |

---

## 3.5 整改状态（0.6.35，2026-12-21）

| ID | 状态 | 落地位置 |
| --- | --- | --- |
| R-01 | ✅ 已改 | CLI `bcd remove` / `bcd fw del` 加 `--force` + 交互确认；GUI 六处破坏性操作前 `ask_yes_no` |
| R-02 | ✅ 已改 | `vhd-core::tune_offline` 关键项失败即 `Err` |
| R-03 | ✅ 已改 | `vhd-core::{protected_letters,is_protected,guard_letter}`；`precheck` 抢先拦截；`tune` / `tune_offline` / `pagefile_target` 同步 |
| R-04 | ✅ 已改 | `vhd-core::diskpart::run` 退出码为主 + 关键字收窄 |
| R-05 | ✅ 已改 | `expand_on_mount` → `win::reg_get_dword`（`RegQueryValueExW`） |
| R-06 | ✅ 已改 | `vhd-core::tune` 关键项（关休眠、限制页面文件）失败即 `Err` |
| R-07 | ✅ 部分 | 新增 8 项契约测试（diskpart 正反两向、保护盘符），共 95 项；仍缺“伪造外部命令”的端到端集成测试 |
| R-08 | ✅ 已改 | `win::mount_iso` 15 秒 + 两类失败分开报 |
| R-09 | ✅ 已改 | `install::apply_image` 保留最后 20 行；无进度不失败时留输出 |
| R-10 | ✅ 已改 | `obf_data::KEY_VERSION`/`KEY_MARKER` + `obf::key_ok()`；`tools/gen-obf.ps1` 同步 |
| R-11 | ⬜ 部分 | R-08/R-09/保护盘符处已补“下一步骤”措辞；失败码 → 标准建议表未做 |

---

## 4. 改善实施建议顺序

建议按以下顺序实施，每阶段结束后自测并更新本报告对应项状态：

### 第 1 阶段：安全加固（最高优先，建议先做）

| 顺序 | 问题 ID | 动作 |
|------|---------|------|
| 1 | R-01 | 在 CLI/GUI 的 BCD/固件删除与 `adopt_child_entry` 父盘条目清理前增加二次确认（CLI 支持 `--force`，GUI 复用 `ask_yes_no`） |
| 2 | R-02 | `tune_offline` 增加执行前确认与关键项失败上报；收紧 `failed.len() >= 5` 阈值 |
| 3 | R-03 | 恢复可配置保护盘符列表，默认包含 `SystemDrive`；破坏性操作入口校验；更新 README |

### 第 2 阶段：健壮性提升

| 顺序 | 问题 ID | 动作 |
|------|---------|------|
| 4 | R-04 | `diskpart::run` 以退出码为主判断失败，关键字仅作辅助 |
| 5 | R-05 | `expand_on_mount` 改为 Win32 注册表直读，移除 `reg.exe` 文本解析 |
| 6 | R-06 | `tune()` 关键项失败返回 `Err`，区分关键/非关键项 |

### 第 3 阶段：测试与可维护性

| 顺序 | 问题 ID | 动作 |
|------|---------|------|
| 7 | R-07 | 补充基于伪造外部命令输出的集成式测试；`docs/` 增加 CI 测试覆盖说明 |
| 8 | R-08 / R-09 | `mount_iso` 超时策略优化；`apply_image` 进度解析失败回退 |
| 9 | R-10 | 混淆 KEY 增加版本标记或简化混淆范围 |

---

## 5. 附录：审查过的文件清单

### 源码（共 20 个 `.rs`，不含 target/ 生成文件）

| 文件 | 行数约 | 主要职责 |
|------|--------|----------|
| `crates/vhd-core/src/lib.rs` | 1634 | 核心逻辑、VHD 头解析、差分链、瘦身、SHA-256、ISO 挂载 |
| `crates/vhd-core/src/diskpart.rs` | 67 | diskpart 子进程引擎 |
| `crates/vhd-core/src/win.rs` | 1223 | Win32 薄绑定（卷、内存、固件、注册表、GPT、UEFI 变量、VirtDisk） |
| `crates/vhd-core/src/pagefile.rs` | 481 | 页面文件读写（在线 + 离线 hive） |
| `crates/vhd-core/src/integrity.rs` | 207 | 程序自校验（SHA-256 校验槽） |
| `crates/vhd-core/src/obf.rs` | 52 | 字符串异或混淆 |
| `crates/vhd-core/src/obf_data.rs` | 24 | 混淆数据（注册表键、diskpart.exe） |
| `crates/vhd-bcd/src/lib.rs` | 3829 | BCD 读写、启动项管理、引导扫描/修复、NVRAM |
| `crates/vhd-bcd/src/install.rs` | 1200+ | 一键装系统主流程（dism、bcdboot、离线瘦身、SetupComplete） |
| `crates/vhd-cli/src/main.rs` | 978 | CLI 调度 |
| `crates/vhd-cli/src/args.rs` | 857 | 手写参数解析 |
| `crates/vhd-cli/src/help.rs` | 487 | 帮助文本 |
| `crates/vhd-cli/src/console_out.rs` | 209 | 控制台代码页转码输出 |
| `crates/vhd-gui/src/main.rs` | 5780 | GUI 主界面（6 个 Tab、日志、字体、渲染后端选择） |
| `crates/vhd-gui/src/soft.rs` | 977 | 纯软件 GDI 渲染兜底 |
| `crates/vhd-gui/src/filebrowse.rs` | 374 | 内置文件浏览器 |
| `Cargo.toml` | 25 | 工作区配置与 release profile |
| 各 crate `Cargo.toml` | 4 个 | 依赖声明 |

### 文档（参考）

- `README.md`：用途、用法、安全约定、进度表
- `docs/00_复刻与演进计划_2026-12-14.md`：原版判定、分层设计、阶段计划、风险登记
- `docs/01_实测进度_v13_2026-12-15.md`：v1→v13 实测记录与踩坑
- `docs/02_引导修复与页面文件_v20_2026-12-15.md`：v14→v20 引导修复与页面文件实测
- 其余 `docs/03~51`：后续迭代文档（未逐一展开阅读，但覆盖了界面、UEFI NVRAM、加固等主题）

---

## 6. 总体评价

**工程成熟度：高。** 代码以真实现场坑点为驱动做防御性编程，差分链保护、BCD 回滚、编码处理、PE 兜底方案都做得扎实，是值得参考的 Windows 系统级 Rust 工程示例。

**主要风险集中在破坏性操作的缺乏二次确认**（R-01/R-02）以及文档与代码不一致的 F 盘保护（R-03）。按上述第 1 阶段完成安全加固后，项目的可用性和安全性将有显著提升。

---

**报告使用方式**：将各问题 ID 对应到代码位置，按“改善实施建议顺序”逐项修改；每项修改完成后，在本报告对应“验收标准”处勾选，并可更新 `docs/` 中的实测记录。