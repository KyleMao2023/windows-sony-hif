# Sony HIF for Windows and Photoshop

[简体中文](README.zh-CN.md) · [Download for Windows](https://github.com/KyleMao2023/windows-sony-hif/releases) · [Android editor · no root](https://github.com/KyleMao2023/android-sony-hif)

**Pick your shots in File Explorer, right-click to copy or export JPEGs, or drag the original HIF into Photoshop.** For an HLG sunset or a backlit portrait, choose 32-bit linear HDR to keep highlights above reference white available for editing.

Supports 10-bit Sony HEIF photos in 4:2:0, 4:2:2 and 4:2:2 HLG. The two components work independently.

## Which download do I need?

| Goal | ZIP to look for in Releases | First thing to try |
| --- | --- | --- |
| Browse thumbnails, open in Microsoft Photos, copy to clipboard or batch-export JPEGs | [Windows WIC](heif-wic/README.md) · `sony-heif-windows-wic-…-win64.zip` | Select one or more `.HIF` files, right-click → **Show more options** → **复制为 JPG** (Copy as JPG) or **导出为 sRGB JPG** (Export as sRGB JPG). |
| Edit the 10-bit source in Photoshop | [Photoshop plug-in](heif-ps-plugin/README.md) · `sony-heif-photoshop-plugin-…-win64.zip` | Open or drag in a `.HIF` file to see the Sony HIF import dialog. |

1. Choose the ZIP you need from [Releases](https://github.com/KyleMao2023/windows-sony-hif/releases) and extract it. Save any edits in Photos before installing WIC. Close Photoshop before installing the plug-in.
2. Open PowerShell as Administrator in the extracted folder. Run `.\install.ps1` to install or `.\uninstall.ps1` to remove that component.
3. If you want both, extract and install them separately. Photoshop can read `.HIF` with the plug-in alone.

Tested on Windows 11 x64 and Photoshop 2026 x64. Check the notes for your release to see which features it includes.

## Three ways to use the same HLG photo

**Browse.** The Windows Imaging Component (WIC) decoder maps HLG highlights to SDR for viewing in Explorer and Photos. It can tag wide-gamut output with a Display P3 profile and rotates portrait shots during decoding.

**Share.** The Explorer menu offers two sharing workflows:
- **复制为 JPG** (`0.2.2+`, Copy as JPG): Silently transcodes to sRGB JPEGs in a temporary cache folder and puts them on the clipboard (`CF_HDROP`) with zero clutter in your photo folder. Choose **原图 (100%)** or **小图 (长边 2560px)**; multi-file selections coalesce into one clipboard batch so you can press `Ctrl + V` in WeChat, QQ or other apps.
- **导出为 sRGB JPG** (Export as sRGB JPG): Saves JPEGs next to your originals with BT.2100 or ACES Filmic and full size, 50% or 25% (e.g., 25% turns a 9504 × 6336 landscape shot into 2376 × 1584).

<p align="center">
  <img src="assets/images/explorer-context-menu.jpg" alt="Sony HIF thumbnails, preview pane, and Copy/Export JPG context menus in Windows 11 File Explorer" width="880" />
  <br /><sub>Windows 11 File Explorer showing Sony <code>.HIF</code> thumbnails, the preview pane, and the right-click Copy as JPG / Export as sRGB JPG menus</sub>
</p>

**Edit.** Open the original `.HIF` directly in Photoshop. The plug-in decodes the source independently of the 8-bit viewing path and imports available EXIF and XMP metadata.

| Import mode | When to choose it |
| --- | --- |
| **32-bit Float Linear HDR** | Adjust highlights in an HLG photo. BT.2020 HLG sources get a linear BT.2020 profile and retain values above reference white. |
| **16-bit Integer Tone-Mapped** | Work in a conventional SDR workflow with highlights rolled off before editing in RGB/16. |
| **16-bit Integer Raw Signal** | Apply a LUT or curve designed for the source signal. This mode keeps encoded RGB values and skips HLG linearization and tone mapping. “Raw Signal” refers to the decoded signal, independent of camera RAW formats. |

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/images/acr-srgb-clipped.jpg" alt="sRGB HIF pulled -1.20 EV in Camera Raw HDR mode with hard-clipped SDR sky" />
      <br /><sub><b>sRGB HIF (DSC06922, 1/50 s, DRO Lv3)</b>: At <code>Exposure -1.20 EV</code>, the histogram hits a hard SDR ceiling (nothing in the HDR zone) and the sky turns flat gray</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/images/acr-hlg-hdr-recovered.jpg" alt="HLG HIF opened as 32-bit linear HDR and pulled -1.20 EV in Camera Raw HDR mode recovering sunset clouds" />
      <br /><sub><b>HLG HIF (DSC06923, 1/100 s, DRO off in HLG)</b>: Opened as 32-bit linear HDR, the histogram extends smoothly into the HDR zone and recovers layered clouds and warm glow at the same <code>-1.20 EV</code></sub>
    </td>
  </tr>
</table>
<p align="center"><sub>Consecutive shots of the same scene (<code>ISO 125 · 99 mm · f/8</code>) edited in Camera Raw 18.0 HDR mode with identical settings (<code>Exposure -1.20 / Contrast +4 / HDR Limit +4.0</code>); the brighter shadows on the left come from in-camera DRO Lv3 combined with the 1-stop slower shutter (click either image to inspect the histogram).</sub></p>

## How fast are 60 MP previews?

Both components can use a smaller embedded image for preview requests when available. Full-size opens and JPEG exports use the primary image. The embedded preview may differ slightly in tone or framing.

| Test | 0.2.1 | Optimized 0.2.1-perf |
| --- | ---: | ---: |
| Photoshop plug-in preview | 728.5 ms | **71.9 ms** |
| Photoshop plug-in 32-bit float import stage | 1154.1 ms | **555.3 ms** |
| WIC peak working set through first pixel request | 1452.2 MiB | **764.1 MiB** |

The [benchmark](tests/measure.ps1) used six 9504 × 6336 files on one laptop. Times are the mean of the per-file medians over three runs. Memory is the highest observed peak. Timings cover the measured calls only, excluding app startup, UI rendering and Explorer caching. All 24 full-image checks and 16 JPEG checks matched the baseline on this set. [Full results and methodology in Chinese](tests/performance.zh-CN.md)

## Compatibility and troubleshooting

- WIC registers `.hif`, `.heif` and `.heic` and excludes AVIF. Run `.\install.ps1 -SkipContextMenu` to skip Explorer menu registration.
- The Photoshop plug-in reads `.HIF` only. Save edits to another format supported by Photoshop.
- If an HLG image darkens shortly after opening in Photos, compare the result with Windows Auto Color Management (ACM) on and off. See the [WIC notes](heif-wic/README.md).
- When reporting a problem, include the OS and app versions, camera model, file format and steps to reproduce it. Specify whether it affects thumbnails, full images, clipboard copy, export or Photoshop import.

## Build from source

Both components share the vendored [heic-decoder](vendor/heic-decoder). Install Rust with the `x86_64-pc-windows-gnu` target and MinGW-w64 `g++` and `windres`. For WIC alone, run `.\heif-wic\build.ps1`. To package both components, include the [Photoshop C++ SDK](https://github.com/AdobeDocs/photoshop-cpp-sdk).

```powershell
git clone https://github.com/AdobeDocs/photoshop-cpp-sdk sdk\photoshop-cpp-sdk
.\build-all.ps1
```

Build outputs go to each component's `build/` folder and ZIPs go to `dist/`. [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
