# heif-wic —— Windows WIC 索尼 `.HIF` / HEIF 解码器

[English](README.md)

基于纯 Rust 解码库 [heic-decoder](https://github.com/Multipad-cyber/heic-decoder-rust) 封装的 Windows Imaging Component（WIC）COM 解码器（`heif_wic.dll`）。安装后，**Windows 资源管理器缩略图**与**微软照片（Photos）**即可直接流畅浏览 Sony 10-bit 4:2:0 / 4:2:2 / 4:2:2 HLG `.HIF` 照片。

## 测试环境

- **系统与看图**：Windows 11 x64、Windows 资源管理器、Microsoft Photos
- **显色建议**：查看 Sony HLG `.HIF` 时，建议关闭 Windows“设置 → 系统 → 显示 → 颜色管理 → **自动管理应用的颜色 (ACM)**”，否则微软照片会在开图约 0.5 秒后读取容器 `colr/nclx (tc=18)` 叠加额外的异步压暗。

## 技术设计与色彩管线

- **格式匹配与优先级**：向 WIC `BitmapDecoders` 注册 `.hif`、`.heic`、`.heif` 后缀及 ISO BMFF `ftyp` 模式匹配（`ArbitrationPriority = 10`），同时严格排除 `avif`/`avis` 品牌，不抢占系统或第三方 AVIF 解码。
- **高色准像素管线**：内部以 16-bit / `f32` 高精度解码；对 HLG 照片执行 **中性标准 ITU-R BT.2100/BT.2408 HLG OOTF（`gamma=1.05`，漫反射白 `0.75 → 1.00`）→ BT.2020 至 Display P3 色域转换 → 高于 `0.30` 的亮度驱动 C1 有理肩部压缩与恒色相色域映射（锚点 `0.70`）**，消除蓝天与橙黄树梢等互补色边界的白色抠图边与高光偏色，并通过零均值 **4×4 Bayer 有序抖动**量化至 `32bppBGRA`，消除 8-bit 蓝天断层。
- **标准 ICC v4 嵌入**：内嵌通过 Windows WCS/D2D 校验的 **Display P3 ICC v4** 描述文件（完整 `desc`、`text`、`para` sRGB TRC 标签）。
- **竖拍方向**在解码时直接应用到像素上。WIC 元数据接口将方向报告为 `1`，避免二次旋转。该接口仅支持方向查询。

## 右键菜单快速复制 / 导出 sRGB JPG（`heif_export.exe`）

在资源管理器中右键单击 `.hif`、`.heif` 或 `.heic` 文件，Windows 11 用户可选择 **「显示更多选项」**（或直接 `Shift + 右键`）。`0.2.2+` 版本会提供以下两个级联子菜单（较早版本只有导出菜单）：

### 1. 「复制为 JPG」（静默转码到剪贴板，适合直接粘贴到微信/QQ）

- **原图 (100%)**：静默转为原始分辨率 sRGB JPG 并写入系统剪贴板
- **小图 (长边 2560px)**：按长边上限 `2560px` 等比缩放（小图不放大）并写入系统剪贴板，体积更轻、适合即时发送

特点：
- **零目录污染**：临时文件保存在 `%TEMP%\CustomHeifWicClip\` 并自动清理过期批次，不会在原照片目录残留多余 JPG；
- **多选粘贴**：选中多张 `.HIF` 后，会把临时 JPG 合并写入同一份剪贴板文件列表（`CF_HDROP`）。在支持粘贴文件的应用（如微信/QQ）中按 `Ctrl + V` 即可，最终以图片还是附件形式发送由接收应用决定；
- 转换成功时无控制台黑框、无额外确认弹窗。

### 2. 「导出为 sRGB JPG」（输出到原目录，内置 2 × 3 = 6 个预设）

- **BT.2100 - 原图 (100%)** → `<原名>_bt2100.jpg`（标准保色相还原、暗部细节自然）
- **BT.2100 - 50%** → `<原名>_bt2100_50.jpg`
- **BT.2100 - 25%** → `<原名>_bt2100_25.jpg`（适合发微信/即时分享）
- **ACES Filmic - 原图 (100%)** → `<原名>_aces.jpg`（电影感 S 曲线、对比更扎实）
- **ACES Filmic - 50%** → `<原名>_aces_50.jpg`
- **ACES Filmic - 25%** → `<原名>_aces_25.jpg`

特性说明：
- 调用 Rust 解码静态库、Windows WIC Fant 抗锯齿缩放器与 WIC JPEG 编码器（默认 `quality=92`），无控制台黑框闪烁；
- 像素转换至标准 **sRGB** 色域并附带轻量 `sRGB IEC61966-2.1` ICC v4 配置，便于跨设备分享；
- 支持多选批量导出（内置互斥锁排队，避免多进程并发争抢内存与 CPU）；
- 亦支持命令行调用：
  ```powershell
  & "C:\Program Files\CustomHeifWic\heif_export.exe" --tonemap aces --scale 50 --quality 92 "DSC06556.HIF"
  & "C:\Program Files\CustomHeifWic\heif_export.exe" --clipboard --tonemap bt2100 --max-edge 2560 "DSC06556.HIF"
  ```

## 安装与卸载

### 安装（管理员权限 PowerShell）

```powershell
.\install.ps1
```

`install.ps1` 会执行：
1. 结束可能占用旧 DLL 的 `Photos` 进程；
2. 将 `heif_wic.dll` 与 `heif_export.exe` 复制到 `C:\Program Files\CustomHeifWic\`；
3. 为 `ALL APPLICATION PACKAGES`（`*S-1-15-2-1`）授予读取与执行权限，使 UWP 版“微软照片”能够正常加载该 COM 组件；
4. 调用 `regsvr32.exe /s` 注册 WIC 解码器，并调用 `heif_export.exe --register-menu` 为 `.hif` / `.heif` / `.heic` 注册右键导出子菜单（加 `-SkipContextMenu` 可跳过菜单注册）。

如需验证系统是否已优先选中本解码器：

```powershell
.\install.ps1 -VerifyFiles "你的照片.HIF","普通手机.HEIC"
```

### 卸载

```powershell
.\uninstall.ps1
```

会清理 `.hif` / `.heif` / `.heic` 的右键导出子菜单、反注册 COM 组件并删除 `C:\Program Files\CustomHeifWic`。（若资源管理器仍占用 DLL 句柄，重启资源管理器或重启电脑后再删目录即可。）

## 修改与从源码编译

```powershell
.\build.ps1
```

产物生成在 `build\heif_wic.dll`、右键导出工具 `build\heif_export.exe`、本地加载验证工具 `build\test_heif_local.exe` 以及系统仲裁检查工具 `build\verify_heif_wic.exe`。

### 常见二次开发入口

- **Tone Mapping 曲线与输出色域**：`rust-heif-dec/src/lib.rs`（`heif_wic_decode_ex` 支持标准 BT.2100 / ACES Filmic 及 Display P3 / sRGB）。
- **右键导出预设与缩放/画质**：`heif_export.cpp`（默认 JPEG 质量 `0.92f`、菜单注册逻辑 `RegisterContextMenu`）。
- **接管的后缀与优先级**：`heif_wic.cpp`（`DllRegisterServer` 注册表项与 `QueryCapability`）。
