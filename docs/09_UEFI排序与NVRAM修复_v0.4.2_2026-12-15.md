# v0.4.2 · UEFI 启动序列修复（顺序改不动 / 删除 / 权限判定）

时间：2026-12-15　版本：0.4.1 → 0.4.2

## 现象

熟人以管理员运行 0.4.1（`C:\Users\Administrator\Desktop\VHDXTool_v0.4.1_x64\`），
「启动管理 → UEFI 启动序列」能列出启动项，但**上移/下移点了一点反应都没有**。

## 主因（代码级）

GUI 的上移/下移分支是这样写的：

```rust
self.fw_loaded = false;
self.load_fw();          // ← 这里把 busy 置真
self.spawn("调整固件启动顺序", ...);  // ← spawn 见 busy=true 直接 return
```

`load_fw()` 内部 `self.busy = true`，而 `spawn()` 开头是 `if self.busy { return; }`。
于是**写入线程根本没启动**，NVRAM 没有任何变化，日志也没有任何输出——
表现就是“点不动”，而且不报错、不提示，最容易被当成“权限问题”或“固件限制”。

删除、有效/隐藏切换也用了同样的“先 reload 再 spawn”顺序，同一个坑；
「下次启动」漏了刷新，标记会滞留。

## 一并修掉的其它 UEFI 问题

| # | 问题 | 旧行为 | 修法 |
|---|---|---|---|
| 1 | 先 load_fw 再 spawn | 写入被静默丢弃 | 加 `reload_fw` 标志，写入完成后在 `Msg::Done` 里统一重读 |
| 2 | spawn 被忽略无提示 | 无声无息 | 日志明确写「上一个操作还在进行，已忽略」 |
| 3 | 删变量传 NULL 缓冲 | Win32 判参数错误，误报“固件不允许删除” | 用 1 字节哑缓冲 + 长度 0，失败再退化试 NULL |
| 4 | 权限判定 | `AdjustTokenPrivileges` 返回 TRUE 就当拿到特权（它不赋上权限也返回 TRUE） | 追加检查 `GetLastError()==ERROR_NOT_ALL_ASSIGNED` |
| 5 | 写入假成功 | 只看 API 返回值 | `BootOrder` 写完回读比对，不一致就报期望/实际值 |
| 6 | BootNext | 不校验、不回读；删除项时不清 BootNext | 校验变量存在 → 写 → 回读；删除时一并清除 |
| 7 | 僵尸序号 | BootOrder 残留（变量已删）序号原样写回，固件整笔拒绝 | 只保留真实存在的 `Boot####` |
| 8 | 空描述项 | 被过滤出列表，改顺序时被挤到末尾 | 不再过滤（raw ≥ 6 即收录） |
| 9 | 顺序按钮边界 | 首/末项点了没反应 | 提示「已经是第一项/最后一项」「请先选择启动项」 |
| 10 | 下次启动 | 无法取消、标记不刷新 | 再点一次即清除；写后统一刷新 |
| 11 | 错误信息 | 只有“失败”两字 | 带 Win32 错误码解释（拒绝访问/参数错误/找不到元素/缺少特权） |
| 12 | 空列表文案 | 一律“没有读取到固件启动项” | 区分：没权限 / BootOrder 为空 / bcdedit 也读不到 |

## 命令行（排障用，需管理员）

```
vhd1k.exe bcd fw nvram                 # 列出 Boot####：描述/启动文件/分区/有效·隐藏
vhd1k.exe bcd fw order 0003 0000 0001  # 全给序号 → 直写 BootOrder（NVRAM）
vhd1k.exe bcd fw order {guid} ...      # 给 GUID → 仍走 bcdedit
```

## 验证

- `cargo build --release` 通过（vhd-core / vhd-bcd / vhd-gui / vhd-cli 全绿）。
- `cargo test -p vhd-bcd`：8 项通过。
- `mark-integrity.ps1 -Verify`：vhd1k-gui.exe `68f92209…c6ee4`、vhd1k.exe `c172a79d…96ef3` 通过。
- 非管理员会话实测：`bcd fw nvram` 现在明确提示“需要管理员”，而不是笼统的“没读到”。
- **未验证**：管理员会话下真实写 BootOrder / 删 Boot#### 的成功路径
  （本机 agent 会话是 UAC 过滤令牌，无法读 UEFI 变量）。交给试用机复验。

## 产物

- `D:\VHDXTool_v0.4.2_x64.zip`（11,285,339 B）
  SHA-256 `AB2F7916FB0E1E29F6E03CAEF11206D9D92193A8A3E17077741B6FFFDBEC4C44`
- 桌面与 `D:\VHD_OneKey\` 各一份同哈希副本。
- `dist\isotools\`：vhd1k.exe 816,640 B / vhd1k-gui.exe 5,472,256 B / opengl32.dll / 使用说明.txt（已加 0.4.2 章节）

## 复验步骤（试用机）

1. 解压 0.4.2，右键 → 以管理员身份运行 `vhd1k-gui.exe`。
2. 「启动管理 → UEFI 启动序列」，应列出 Boot0000/0001/0003（带描述与启动文件）。
3. 选一项点上移/下移：日志应出现「[完成] 固件启动顺序已更新（NVRAM）」，列表顺序随之变化。
4. 若报「BootOrder 写入后回读不一致」或「拒绝访问」，把日志原文发回来——
   那就是固件层拒绝写入，需要在 BIOS 里改，或改用 BootNext（「下次启动」）绕开。