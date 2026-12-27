# 在 Windows 看索尼 HIF，在 Photoshop 修 HLG

[English](README.md) · [下载 Windows 版](https://github.com/KyleMao2023/windows-sony-hif/releases) · [Android 免 Root 编辑器](https://github.com/KyleMao2023/android-sony-hif/blob/main/README.zh-CN.md)

**从存储卡拷出 `.HIF`，就能在资源管理器里挑片。** 要发微信/QQ，右键选 **「复制为 JPG」** 静默转码到剪贴板，切过去直接 `Ctrl + V`；要留存副本，右键批量 **「导出为 sRGB JPG」**。要细调逆光人像或晚霞，把原片拖进 Photoshop，选择 32 位浮点线性 HDR，保留 HLG 高光供后期调整。

支持索尼相机的 10-bit HEIF 照片，覆盖 4:2:0、4:2:2 和 4:2:2 HLG。两款工具可独立安装。

## 我该下载哪个包？

| 我想做什么 | 在 Releases 中选 | 安装后怎么试 |
| --- | --- | --- |
| 看缩略图、用微软照片打开、右键复制或批量转 JPG | [Windows WIC](heif-wic/README.zh-CN.md) · `sony-heif-windows-wic-…-win64.zip` | 选中 1 张或多张 HIF，右键 → 显示更多选项 → **复制为 JPG**（直接粘贴发图）或 **导出为 sRGB JPG** |
| 把 10-bit 原片直接导入 Photoshop | [Photoshop 插件](heif-ps-plugin/README.zh-CN.md) · `sony-heif-photoshop-plugin-…-win64.zip` | 打开或拖入一张 HIF，确认出现「Sony HIF 导入选项」 |

1. 在 [Releases](https://github.com/KyleMao2023/windows-sony-hif/releases) 下载所需组件的 ZIP，分别解压。安装 WIC 前保存好微软照片中的编辑，安装插件前关闭 Photoshop。
2. 用管理员权限打开 PowerShell，进入对应解压目录，运行 `.\install.ps1`。卸载时在同一目录运行 `.\uninstall.ps1`。
3. 两个组件都需要时，分别安装即可。仅安装 Photoshop 插件也能直接打开 `.HIF`。

实测环境为 Windows 11 x64 和 Photoshop 2026 x64。功能随发布版本变化，请对照对应版本的发布说明。

## 同一张 HLG 照片，三种用法

**挑片**　资源管理器和微软照片通过 WIC 查看照片。HLG 高光会映射到 SDR，广色域照片可带 Display P3 色彩配置。适合在普通屏幕上选片，竖拍照片在解码时转正。

**分享**　右键提供两种发图方式：
- **「复制为 JPG」**（`0.2.2+`）：静默转为 sRGB JPG 到系统临时目录并写入剪贴板（`CF_HDROP`），可选 **原图 (100%)** 或 **小图 (长边 2560px)**，支持多选自动合并，不污染原照片目录，切到微信/QQ 等应用按 `Ctrl + V` 即可发送。
- **「导出为 sRGB JPG」**：在原片旁边批量生成 JPG，可选 BT.2100 或 ACES Filmic，尺寸有原尺寸、50% 和 25%（例如 9504 × 6336 选 25% 输出为 2376 × 1584）。

<p align="center">
  <img src="assets/images/explorer-context-menu.jpg" alt="Windows 11 资源管理器中的索尼 HIF 缩略图、右侧预览窗格与右键复制/导出 JPG 菜单" width="880" />
  <br /><sub>Windows 11 资源管理器直接渲染索尼 <code>.HIF</code> 缩略图与预览窗格，右键可「复制为 JPG」或「导出为 sRGB JPG」</sub>
</p>

**精修**　直接把原始 `.HIF` 拖入 Photoshop，插件独立解码，绕过看图用的 8 位输出。导入时可带入 EXIF 和 XMP。

| Photoshop 导入模式 | 适合什么情况 |
| --- | --- |
| **32 位浮点线性 HDR** | 想从 HLG 高光里找回层次。对 BT.2020 HLG 照片使用线性 BT.2020 配置，保留高于参考白的数值。 |
| **16 位整数色调映射** | 想按常规 SDR 流程修图。先压缩高光，再进入 RGB/16 文档。 |
| **16 位整数原始信号** | 已有适配源信号的 LUT 或曲线。保留编码后的 RGB 信号，跳过 HLG 线性化与色调映射。此选项与相机 RAW 格式无关。 |

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/images/acr-srgb-clipped.jpg" alt="sRGB HIF 在 Camera Raw 中拉低曝光 -1.20 EV 后高光死灰、直方图停在 SDR 区" />
      <br /><sub><b>sRGB HIF（DSC06922，1/50 s，DRO Lv3）</b>：同参数 <code>曝光 -1.20 EV</code> 下，直方图在 SDR 区硬截断（HDR 区为空），天空高光已不可找回</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/images/acr-hlg-hdr-recovered.jpg" alt="HLG HIF 经 32 位线性 HDR 导入后在 Camera Raw 中拉低曝光 -1.20 EV 找回云层与夕阳高光" />
      <br /><sub><b>HLG HIF（DSC06923，1/100 s，HLG 自动关 DRO）</b>：经 32 位线性 HDR 导入，直方图平滑延伸至 HDR 区，同参数 <code>曝光 -1.20 EV</code> 完整找回云层与夕阳层次</sub>
    </td>
  </tr>
</table>
<p align="center"><sub>同机位连续拍摄（<code>ISO 125 · 99 mm · f/8</code>），在 Camera Raw 18.0 HDR 模式下应用完全相同的 <code>曝光 -1.20 / 对比度 +4 / HDR 限制 +4.0</code>；左图暗部偏亮来自机身 DRO Lv3 与慢 1 档快门叠加（点击图片可放大查看直方图细节）。</sub></p>

## 6000 万像素照片的预览有多快？

有可用内嵌预览时，WIC 和 Photoshop 插件可以直接取用小图。正常打开和 JPG 导出都读取主图。内嵌预览的色调和边缘可能与主图略有差异。

| 测试项目 | 0.2.1 | 优化版 0.2.1-perf |
| --- | ---: | ---: |
| Photoshop 插件预览 | 728.5 ms | **71.9 ms** |
| Photoshop 插件 32 位浮点导入阶段 | 1154.1 ms | **555.3 ms** |
| WIC 首次取像素的进程峰值工作集 | 1452.2 MiB | **764.1 MiB** |

以上为同一台笔记本上 6 张 9504 × 6336 照片的[测试记录与复测方法](tests/performance.zh-CN.md)。耗时取各图 3 轮中位数再平均，峰值取所有运行中的最大值。计时范围仅含相应接口，未计应用启动、界面绘制或缓存。该组样片的 24 组全图输出和 16 组 JPG 校验值均与基线一致。

## 使用范围与排查

- WIC 注册 `.hif`、`.heif`、`.heic`，排除 AVIF。如只需看图，可用 `.\install.ps1 -SkipContextMenu` 跳过菜单注册。
- Photoshop 插件仅注册 `.HIF` 读取。编辑完成后请另存为 Photoshop 支持的其他格式。
- 如果微软照片打开 HLG 后又变暗，请参考 [WIC 显色说明](heif-wic/README.zh-CN.md)，对比 Windows 自动颜色管理（ACM）开关的效果。
- 反馈问题时请附系统与应用版本、相机型号、拍摄格式和出错步骤，并注明问题发生在缩略图、主图、剪贴板复制、导出还是 Photoshop 导入。

## 从源码构建

两个组件共享仓库内的 [heic-decoder](vendor/heic-decoder)。准备 Rust 的 `x86_64-pc-windows-gnu` 目标和 MinGW-w64 的 `g++`、`windres`。只构建看图组件可直接运行 `.\heif-wic\build.ps1`。一起打包还需 [Photoshop C++ SDK](https://github.com/AdobeDocs/photoshop-cpp-sdk)。

```powershell
git clone https://github.com/AdobeDocs/photoshop-cpp-sdk sdk\photoshop-cpp-sdk
.\build-all.ps1
```

产物位于各组件的 `build/`，安装包位于 `dist/`。[MIT 许可](LICENSE) · [第三方声明](THIRD_PARTY.md)
