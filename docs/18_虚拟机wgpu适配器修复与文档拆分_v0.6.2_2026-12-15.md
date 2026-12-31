# 0.6.2 虚拟机 GUI 打不开的根因与修复 + 说明文档拆分

- 日期：2026-12-15
- 版本：0.6.2（`Cargo.toml` / `res\vhdxtool.rc` 三处同步）
- 作者：yfg001-123

## 一、用户现场

Hyper-V 虚拟机（`YF-NB 上的 WIN-VPC01`，Win11 10.0.28000.2818，UEFI Gen2）里双击
`D:\VHD Tool\vhd1k-gui.exe`（0.6.0）：

```
界面初始化失败：
wgpu(D3D12/Vulkan): WGPU error: Failed to create wgpu adapter,
no suitable adapter found: request_adapters returned None
```

即 wgpu 连候选适配器都拿不到，是 0.6.0「砍掉 Mesa opengl32.dll、改纯 wgpu」之后
留下的硬伤。

## 二、根因（两处叠加）

1. **dx12 后端根本没编进 exe。**
   `egui-wgpu 0.31.1` 对 wgpu 的依赖是 `default-features = false, features = ["wgsl"]`，
   eframe 自己也没补后端特性。实测 `cargo tree -p wgpu -e features` 只有
   `wgpu-core feature "gles"` 与 `"vulkan"` —— **没有 dx12**。
   于是 DXGI 一个适配器都枚举不到，连 WARP 都不在名单里。
2. **默认选适配器会跳过软件适配器。**
   `egui-wgpu/src/lib.rs::request_adapter` 把 `force_fallback_adapter` 硬编码为
   `false`，wgpu-core 因此过滤掉 `DeviceType::Cpu`（WARP）。无独显的机器上
   WARP 是唯一可用适配器，结果就是 `None`。

另外 `wgpu-hal-24.0.4/src/auxil/dxgi/factory.rs::should_keep_adapter` 只会过滤
「VendorId 5140 + 不带 SOFTWARE 标志 + 名字含 Microsoft Basic Render Driver」的
**集成 WARP**（headless 场景的伪装项）；带 SOFTWARE 标志的 WARP 是保留的，
所以只要 dx12 后端在、枚举结果里就有它。

## 三、修法

1. `crates\vhd-gui\Cargo.toml` 显式加依赖，用特性合并把 dx12 打开：

   ```toml
   wgpu = { version = "24", default-features = false, features = ["dx12"] }
   ```

2. `main.rs` 新增 `wgpu_config()`，给 `WgpuSetupCreateNew.native_adapter_selector`
   装自定义选择器：先挑「能呈现到窗口」的硬件适配器，没有就挑 `DeviceType::Cpu`
   （WARP），并逐条把枚举结果和最终选择写进 `%TEMP%\vhd1k-gui.log`。
   环境变量 `VHD1K_FORCE_WARP=1` 可强制走软件光栅（自测用）。
3. 渲染路径收敛成单条 wgpu；`--renderer=glow/software` 只打一行提示后按 wgpu 跑。
4. 失败弹窗文案改为「虚拟显卡要设成 Hyper-V/VMware 的合成显卡」，不再提开 3D 加速。

## 四、验证（本机 Win11 + RTX 4060）

默认启动，日志：

```
[wgpu] 适配器：NVIDIA GeForce RTX 4060 Laptop GPU / Vulkan / DiscreteGpu / 可呈现=true
[wgpu] 适配器：AMD Radeon 780M Graphics / Vulkan / IntegratedGpu / 可呈现=true
[wgpu] 适配器：NVIDIA GeForce RTX 4060 Laptop GPU / Dx12 / DiscreteGpu / 可呈现=true
[wgpu] 适配器：Microsoft Basic Render Driver / Dx12 / Cpu / 可呈现=true
[wgpu] 选用：NVIDIA GeForce RTX 4060 Laptop GPU
```

`VHD1K_FORCE_WARP=1` 时选出 `Microsoft Basic Render Driver`，窗口正常打开、
中文与控件渲染正常、版本显示 0.6.2 —— **WARP 能向窗口呈现，DLL 确实不需要**。
（0.6.0 的注释里“WARP 不能呈现”的判断是错的，作废。）

## 五、体积变化

| 项目 | 0.6.1 | 0.6.2 |
| --- | --- | --- |
| vhd1k-gui.exe | 4,031,488 B | 4,328,448 B（+dx12 后端） |
| vhd1k.exe | 888,320 B | 888,320 B |
| opengl32.dll | 0 | 0 |
| 发布目录 | 4 文件 / 4.9MB | 5 文件（多一份版本更新记录）/ 5.2MB |
| zip | 2,568,140 B | 2,710,526 B |
| 工具 ISO v36 | 6,094,848 B（v35） | 6,422,528 B |

## 六、说明文档拆分（用户要求）

- `dist\isotools\使用说明.txt`：只讲「每个功能怎么用」——界面 7 个页面逐步操作、
  命令行每个子命令、7 条常见问题。21,679 B → 12,062 B。
- 新增 `dist\isotools\版本更新记录.txt`：0.6.2 起倒序到 0.3.0 的全部变更，
  以及作者打包/发布顺序。18,378 B。
- 两份都是 UTF-8 无 BOM、LF 行尾（与发布包内其它文本一致）。
- `dist\verify-iso\验证清单.txt` 升到 0.6.2 并新增「八、0.6.2 专项检查」6 条：
  目录无 DLL、GUI 能开、日志里要有 Dx12 适配器与 WARP 选中记录、引导修复回读确认等。

## 七、产物

| 文件 | 大小 | SHA-256 |
| --- | --- | --- |
| `D:\VHDXTool_v0.6.2_x64.zip` | 2,710,526 | `4B2FA9592BC6F6ACB7581B034646784B9BE6B56A86F39D9E6E354364352E905F` |
| `dist\vhd1k-tools-v36.iso` | 6,422,528 | `C76719A68168BA84CBA74CB7C33D1CBE20BFE1B495F0D597A644F821AC8C676E` |
| `dist\vhd1k-verify-v0.6.2.iso` | 6,422,528 | `104C3552ED26F5D1175F04C8E5CEEF874D243B4EE11A84F13858B50C77E550B7` |

exe 完整性戳（`tools\mark-integrity.ps1`，已 `-Verify` 通过）：

- `vhd1k.exe` = `973cc26cb165a5d7823168ec1591755601754cc0135f94a5f59ab6cdbb51a824`
- `vhd1k-gui.exe` = `d34203e7d7e03d5dd451f3a009724b0542e63a060de83687773dcc87b279ea53`

## 八、遗留

- 虚拟机侧仍需用户实测确认：日志出现 `[wgpu] 选用：Microsoft Basic Render Driver`
  且界面可用。若 Hyper-V 把显示适配器设成「Microsoft 基本显示适配器」且禁用了
  WARP（极少数精简系统），才会再次失败，届时日志能直接指出来。
- WinPE 里若无 dxgi/WARP 组件，GUI 仍可能起不来；命令行版不受影响。