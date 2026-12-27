# heif-wic — Windows WIC Sony `.HIF` / HEIF Decoder

[简体中文](README.zh-CN.md)

A lightweight Windows Imaging Component (WIC) COM decoder (`heif_wic.dll`) powered by pure-Rust [heic-decoder](https://github.com/Multipad-cyber/heic-decoder-rust). Enables **Windows Explorer thumbnails** and **Microsoft Photos** to open 10-bit 4:2:0 / 4:2:2 / 4:2:2 HLG Sony `.HIF` files cleanly without requiring Windows Store extensions.

## Tested Environment

- **OS**: Windows 11 x64 + Microsoft Photos + Windows Explorer
- **Display Note**: For Sony HLG `.HIF` photos, turn **off** Windows Settings → System → Display → Color management → **Auto Color Management (ACM)** if Microsoft Photos applies an asynchronous darkening pass ~0.5s after opening `.HIF` due to `colr/nclx (tc=18)`.

## Design & Color Pipeline

- **Format Matching & Priority**: Registers `.hif`, `.heic`, `.heif` container patterns (`ftyp` + `heic`/`heix`/`mif1`/`msf1`...) with `ArbitrationPriority = 10` (`HKEY_LOCAL_MACHINE\SOFTWARE\Classes\CLSID\...` + WIC `BitmapDecoders` registration), while strictly rejecting `avif`/`avis` brands so stock AVIF decoders remain unaffected.
- **Pixel Output**: Decodes internally in 16-bit / `f32` precision, applies **neutral ITU-R BT.2100/BT.2408 HLG OOTF (`gamma=1.05`, diffuse white `0.75 → 1.00`) → BT.2020-to-Display P3 gamut transform → target-luminance C1 rational shoulder above `0.30` with constant-hue gamut projection (`anchor=0.70`)** to eliminate both per-channel hue shifts and `max(R,G,B)` complementary-color border halos, and converts to `32bppBGRA` with a zero-mean **4×4 Bayer ordered dither** to eliminate 8-bit sky banding.
- **Color Profile**: Embeds a spec-compliant ICC v4 **Display P3** profile (`desc` + `text` + `para` sRGB TRC), passing Windows WIC/WCS/Direct2D color-management verification.
- **Orientation** is applied to the pixels during decoding. The WIC metadata reader reports Orientation `1` to prevent a second rotation. It does not expose the complete EXIF block.

## Right-Click Context Menu: Copy / Export sRGB JPEG (`heif_export.exe`)

Right-click a `.hif`, `.heif` or `.heic` file in Explorer (on Windows 11, choose **Show more options** or **`Shift + Right-Click`**). Builds from `0.2.2` onward include both cascading submenus below (earlier builds offer export only):

### 1. "复制为 JPG" (Silent Transcode to Clipboard for WeChat / QQ Paste)

- **原图 (100%)**: Silently converts to full-resolution sRGB JPEG and places it on the clipboard
- **小图 (长边 2560px)**: Downscales to a `2560px` long-edge cap (never upscales) and places it on the clipboard for fast sharing

Highlights:
- **Zero folder clutter**: Temporary JPEGs are written under `%TEMP%\CustomHeifWicClip\` with automatic cleanup of old batches;
- **Multi-select coalescing**: Selecting multiple `.HIF` files merges temporary JPEGs into a single clipboard file list (`CF_HDROP`). Press `Ctrl + V` in any app that accepts pasted files (such as WeChat or QQ); how they are sent depends on the receiving app;
- Successful conversions run silently with no console flash or confirmation dialog.

### 2. "导出为 sRGB JPG" (Save Next to Source, 2 × 3 = 6 Presets)

- **BT.2100 - 原图 (100%)** → `<name>_bt2100.jpg` (neutral hue-preserving BT.2100/BT.2408 look with open shadows)
- **BT.2100 - 50%** → `<name>_bt2100_50.jpg`
- **BT.2100 - 25%** → `<name>_bt2100_25.jpg` (compact, ready for instant messaging)
- **ACES Filmic - 原图 (100%)** → `<name>_aces.jpg` (Stephen Hill ACES Fitted S-curve contrast)
- **ACES Filmic - 50%** → `<name>_aces_50.jpg`
- **ACES Filmic - 25%** → `<name>_aces_25.jpg`

Highlights:
- Uses the Rust static decoder, Windows WIC Fant downscaler, and WIC JPEG encoder (default `quality=92`) with no console window flash;
- Converts pixels to standard **sRGB** and embeds an `sRGB IEC61966-2.1` ICC v4 profile for sharing;
- Serializes multi-file selections via a named mutex to avoid CPU/RAM spikes;
- Also supports CLI invocation:
  ```powershell
  & "C:\Program Files\CustomHeifWic\heif_export.exe" --tonemap aces --scale 50 --quality 92 "DSC06556.HIF"
  & "C:\Program Files\CustomHeifWic\heif_export.exe" --clipboard --tonemap bt2100 --max-edge 2560 "DSC06556.HIF"
  ```

## Installation & Uninstallation

### Install (Administrator PowerShell)

```powershell
.\install.ps1
```

What `install.ps1` does:
1. Stops running Photos processes to unlock the target file.
2. Copies `heif_wic.dll` and `heif_export.exe` to `C:\Program Files\CustomHeifWic\`.
3. Grants `Read & Execute` (`*S-1-15-2-1:(OI)(CI)(RX)`) ACL so UWP apps like Microsoft Photos can load the COM DLL.
4. Registers the COM server via `regsvr32.exe /s` and registers the 6-item Explorer context menu via `heif_export.exe --register-menu` (pass `-SkipContextMenu` to skip menu registration).

Optionally verify which decoder Windows selects for your photos:

```powershell
.\install.ps1 -VerifyFiles "path\to\photo.HIF","path\to\photo.HEIC"
```

### Uninstall

```powershell
.\uninstall.ps1
```

Removes the Explorer export context menu, unregisters the COM server (`regsvr32 /s /u`), and removes `C:\Program Files\CustomHeifWic`. (If Explorer still holds a handle on `heif_wic.dll`, restart Explorer or reboot once, then delete the folder.)

## Modifying & Building from Source

```powershell
.\build.ps1
```

Outputs `build\heif_wic.dll`, `build\heif_export.exe`, `build\test_heif_local.exe`, and `build\verify_heif_wic.exe`.

### Customization Entry Points

- **Tone Mapping / Target Gamut**: `rust-heif-dec/src/lib.rs` (`heif_wic_decode_ex` supports neutral BT.2100 / ACES Filmic and Display P3 / sRGB).
- **Context Menu & Export Quality**: `heif_export.cpp` (default JPEG quality `0.92f` and `RegisterContextMenu`).
- **Registered Extensions & File Patterns**: `heif_wic.cpp` (`DllRegisterServer` registry keys and `MatchPattern` / `QueryCapability`).
