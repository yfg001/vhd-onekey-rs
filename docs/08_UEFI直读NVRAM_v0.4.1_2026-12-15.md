# v0.4.1 · UEFI 启动序列改为直读 NVRAM（bcdedit 打不开存储的机器）

时间：2026-12-15　版本：0.4.0 → 0.4.1

## 现象（试用机反馈）

「启动管理 → UEFI 启动序列」空白，日志报：

```
[失败] 读取固件启动序列：bcdedit 返回失败：
无法打开启动配置数据存储。
系统找不到指定的文件。
```

同一台机器上 BOOTICE 的「设置 UEFI BIOS 启动项」能正常列出
`Boot0000[Windows Boot Manager]`、`Boot0001[EFI HDD Device (SSD)]`、
`Boot0003[USB Drive]`。

## 定位

不是读代码的路径问题（`dump_firmware()` 本来就没传 `/store`），而是**数据源选错了**：

- `bcdedit /enum firmware` 依赖 Windows 的 BCD 存储 + 固件变量两条链路，
  在部分机器上（BCD 存储指向的卷不可解析、CSM 引导、非标准固件实现等）
  会直接以 `ERROR_FILE_NOT_FOUND` 失败——注意是“找不到文件”，不是“拒绝访问”，
  所以跟管理员权限无关（试用机上窗口右上角显示的是「管理员」）。
- BOOTICE 能看到这些项，是因为它**直接读 NVRAM 变量** `BootOrder` / `Boot####`，
  根本不经过 bcdedit。

## 改法

1. **主数据源换成 NVRAM**：界面的启动项列表直接用 `BootOrder` + `Boot####`
   （`EFI_LOAD_OPTION` 解析），bcdedit 的结果只在 NVRAM 读不到时兜底。
   bcdedit 报上述错误时日志降级为「[提示] bcdedit 打不开存储（…），启动项改为直读 NVRAM」。
2. **不再判断“当前是不是 UEFI 引导”**：变量与引导方式无关，CSM/Legacy 引导的机器
   NVRAM 里照样有 UEFI 启动项；能否读到只看权限。
3. **写操作也直写 NVRAM**，不再依赖 bcdedit：
   - 上移/下移 → 重写 `BootOrder`
   - 下次启动 → 写/删 `BootNext`
   - 删除 → 从 `BootOrder` 摘掉 + 删除 `Boot####` 变量
   - 有效/隐藏 → 改写 `EFI_LOAD_OPTION` 的 `Attributes`（bit0 / bit3），其余字节原样回写
4. **写 BootOrder 的安全阀**：当前 `BootOrder` 里存在、但界面这次没包含的项，
   一律追加到末尾，绝不因为界面只认识一部分条目就把别人的启动项抹掉；
   顺序为空时拒绝写入。
5. 列表用「下次启动 · …」标记 `BootNext`；详情页可切换「有效 / 隐藏」。
6. 探测 `Boot####` 的范围从 `0x0000–0x007F` 扩到 `0x0000–0x00FF`，避免固件把项编到高位时漏读。
7. 新增 CLI：`vhd1k.exe bcd fw nvram`（列出 Boot#### 的描述/文件/分区/属性），
   排障时先跑这一条就能判断是权限问题还是固件问题。

## 验证

- `cargo test -p vhd-bcd`：8 项通过（含 EFI_LOAD_OPTION 解析）。
- 本机（R7000，UEFI）非管理员会话：`bcd fw nvram` 按预期提示需要管理员，
  GUI 走 bcdedit 兜底并在日志给出提示——即“权限不足”这条退化路径已验证。
- 直读 NVRAM 的成功路径需要在管理员会话里复验：本机 agent 会话是 UAC 过滤令牌
  （`elevated: False`），无法在此环境读 UEFI 变量；试用机上的 GUI 是管理员运行，
  交由用户确认（预期能列出 Boot0000/0001/0003）。
- 自校验：`mark-integrity.ps1 -Verify` 两个 exe 均通过。

## 产物

- `dist\isotools\`：vhd1k.exe 811,008 B / vhd1k-gui.exe 5,468,672 B / opengl32.dll / 使用说明.txt
- `D:\VHDXTool_v0.4.1_x64.zip`（11,279,689 B）
  SHA-256 `5EEE07CF6BE89ECD4750934C4001A48031BE7D5492ED76D4645C11077CBB4508`
- 桌面与 `D:\VHD_OneKey\` 各一份同哈希副本。

## 风险与限制

- 直写 `BootOrder` / `Boot####` 属固件级操作，写坏会影响开机顺序（BIOS 里可恢复）。
  已加“不丢项”安全阀与空顺序拒绝；仍建议先备份（BIOS 里记下当前顺序）。
- 某些固件对变量写入返回失败（尤其是 `Boot####` 删除），此时会明确报错，不做静默重试。
- 安全启动（Secure Boot）状态下读写这些变量不受影响（它们属于 NV+BS+RT 变量）。