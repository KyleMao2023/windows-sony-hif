#define INITGUID
#include <windows.h>
#include <wincodec.h>
#include <shellapi.h>
#include <shlobj.h>
#include <stdio.h>
#include <stdint.h>
#include <algorithm>
#include <string>
#include <vector>
#include <new>
#include <utility>

extern "C" {
struct HeifWicDecoded {
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t bits_per_channel;
    uint8_t* bgra_ptr;
    size_t bgra_len;
    uint8_t* icc_ptr;
    size_t icc_len;
};

static constexpr uint32_t HEIF_TONEMAP_BT2100 = 0;
static constexpr uint32_t HEIF_TONEMAP_ACES_FILMIC = 1;
static constexpr uint32_t HEIF_GAMUT_DISPLAY_P3 = 0;
static constexpr uint32_t HEIF_GAMUT_SRGB = 1;

int32_t heif_wic_decode_ex(
    const uint8_t* input_ptr,
    size_t input_len,
    uint32_t tone_map,
    uint32_t target_gamut,
    HeifWicDecoded* out);
void heif_wic_free(HeifWicDecoded* decoded);
}

struct ExportOptions {
    uint32_t toneMap = HEIF_TONEMAP_BT2100;
    uint32_t scalePercent = 100;
    uint32_t maxEdge = 0;
    float jpegQuality = 0.92f;
    bool toClipboard = false;
    bool quiet = false;
    bool registerMenu = false;
    bool unregisterMenu = false;
    std::wstring explicitOutput;
    std::vector<std::wstring> inputs;
};

struct DecodedGuard {
    HeifWicDecoded data = {};
    ~DecodedGuard() {
        heif_wic_free(&data);
    }
};

// Expose the Rust-owned buffer to WIC without allocating a second full bitmap.
// Scaler and encoder retain ordinary COM references while reading scanlines.
class DecodedSource final : public IWICBitmapSource {
    LONG refs = 1;
    DecodedGuard owner;
public:
    explicit DecodedSource(DecodedGuard& decoded) {
        owner.data = std::exchange(decoded.data, HeifWicDecoded{});
    }
    const HeifWicDecoded& image() const { return owner.data; }
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID id, void** out) override {
        if (!out) return E_POINTER;
        *out = nullptr;
        if (id != IID_IUnknown && id != IID_IWICBitmapSource) return E_NOINTERFACE;
        *out = static_cast<IWICBitmapSource*>(this);
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return InterlockedIncrement(&refs); }
    ULONG STDMETHODCALLTYPE Release() override {
        ULONG n = InterlockedDecrement(&refs);
        if (!n) delete this;
        return n;
    }
    HRESULT STDMETHODCALLTYPE GetSize(UINT* w, UINT* h) override {
        if (!w || !h) return E_INVALIDARG;
        *w = image().width;
        *h = image().height;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetPixelFormat(WICPixelFormatGUID* fmt) override {
        if (!fmt) return E_INVALIDARG;
        *fmt = GUID_WICPixelFormat32bppBGRA;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetResolution(double* x, double* y) override {
        if (!x || !y) return E_INVALIDARG;
        // Match the unspecified density of CreateBitmapFromMemory.
        *x = *y = 0.0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE CopyPalette(IWICPalette*) override { return WINCODEC_ERR_PALETTEUNAVAILABLE; }
    HRESULT STDMETHODCALLTYPE CopyPixels(const WICRect* rect, UINT stride, UINT size, BYTE* dst) override {
        const auto& img = image();
        WICRect r = rect ? *rect : WICRect{0, 0, (INT)img.width, (INT)img.height};
        if (!dst || r.X < 0 || r.Y < 0 || r.Width <= 0 || r.Height <= 0 ||
            (size_t)r.X + r.Width > img.width || (size_t)r.Y + r.Height > img.height) return E_INVALIDARG;
        size_t row = (size_t)r.Width * 4;
        if (stride < row) return E_INVALIDARG;
        if ((size_t)(r.Height - 1) * stride + row > size) return WINCODEC_ERR_INSUFFICIENTBUFFER;
        const BYTE* src = img.bgra_ptr + (size_t)r.Y * img.stride + (size_t)r.X * 4;
        for (INT y = 0; y < r.Height; ++y)
            memcpy(dst + (size_t)y * stride, src + (size_t)y * img.stride, row);
        return S_OK;
    }
};

struct MutexGuard {
    HANDLE h = NULL;
    bool locked = false;
    explicit MutexGuard(const WCHAR* name) {
        h = CreateMutexW(NULL, FALSE, name);
        if (h) {
            DWORD r = WaitForSingleObject(h, INFINITE);
            if (r == WAIT_OBJECT_0 || r == WAIT_ABANDONED) {
                locked = true;
            }
        }
    }
    ~MutexGuard() {
        if (h) {
            if (locked) ReleaseMutex(h);
            CloseHandle(h);
        }
    }
};

static bool ReadWholeFile(const std::wstring& path, std::vector<uint8_t>& out, std::wstring& err) {
    HANDLE hFile = CreateFileW(
        path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
        NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN, NULL);
    if (hFile == INVALID_HANDLE_VALUE) {
        err = L"无法打开源文件: " + path;
        return false;
    }

    LARGE_INTEGER sz = {};
    if (!GetFileSizeEx(hFile, &sz) || sz.QuadPart <= 0 || sz.QuadPart > (512LL * 1024 * 1024)) {
        CloseHandle(hFile);
        err = L"源文件大小无效: " + path;
        return false;
    }

    out.resize((size_t)sz.QuadPart);
    size_t offset = 0;
    while (offset < out.size()) {
        DWORD toRead = (DWORD)((out.size() - offset) > (16u * 1024u * 1024u)
            ? (16u * 1024u * 1024u)
            : (out.size() - offset));
        DWORD got = 0;
        if (!ReadFile(hFile, out.data() + offset, toRead, &got, NULL) || got == 0) {
            CloseHandle(hFile);
            err = L"读取源文件失败: " + path;
            return false;
        }
        offset += got;
    }
    CloseHandle(hFile);
    return true;
}

static std::wstring BuildDefaultOutputPath(const std::wstring& inputPath, const ExportOptions& opt) {
    size_t slash = inputPath.find_last_of(L"\\/");
    size_t dot = inputPath.find_last_of(L'.');
    std::wstring base = (dot != std::wstring::npos && (slash == std::wstring::npos || dot > slash))
        ? inputPath.substr(0, dot)
        : inputPath;

    const WCHAR* tmTag = (opt.toneMap == HEIF_TONEMAP_ACES_FILMIC) ? L"_aces" : L"_bt2100";
    std::wstring scaleTag;
    if (opt.maxEdge > 0) {
        scaleTag = L"_" + std::to_wstring(opt.maxEdge) + L"px";
    } else if (opt.scalePercent != 100) {
        scaleTag = L"_" + std::to_wstring(opt.scalePercent);
    }
    return base + tmTag + scaleTag + L".jpg";
}

static std::string WideToUtf8(const std::wstring& s) {
    if (s.empty()) return {};
    int needed = WideCharToMultiByte(CP_UTF8, 0, s.data(), (int)s.size(), NULL, 0, NULL, NULL);
    if (needed <= 0) return {};
    std::string out((size_t)needed, '\0');
    WideCharToMultiByte(CP_UTF8, 0, s.data(), (int)s.size(), &out[0], needed, NULL, NULL);
    return out;
}

static std::wstring Utf8ToWide(const std::string& s) {
    if (s.empty()) return {};
    int needed = MultiByteToWideChar(CP_UTF8, 0, s.data(), (int)s.size(), NULL, 0);
    if (needed <= 0) return {};
    std::wstring out((size_t)needed, L'\0');
    MultiByteToWideChar(CP_UTF8, 0, s.data(), (int)s.size(), &out[0], needed);
    return out;
}

static bool EnsureDirectoryExists(const std::wstring& path) {
    if (CreateDirectoryW(path.c_str(), NULL)) return true;
    return GetLastError() == ERROR_ALREADY_EXISTS;
}

static bool GetClipCacheRoot(std::wstring& rootOut, std::wstring& err) {
    WCHAR rawTemp[MAX_PATH] = {};
    DWORD n = GetTempPathW(MAX_PATH, rawTemp);
    if (n == 0 || n >= MAX_PATH) {
        err = L"无法获取系统临时目录。";
        return false;
    }
    WCHAR longTemp[MAX_PATH] = {};
    DWORD ln = GetLongPathNameW(rawTemp, longTemp, MAX_PATH);
    std::wstring base = (ln > 0 && ln < MAX_PATH) ? std::wstring(longTemp) : std::wstring(rawTemp);
    while (!base.empty() && (base.back() == L'\\' || base.back() == L'/')) {
        base.pop_back();
    }
    rootOut = base + L"\\CustomHeifWicClip";
    if (!EnsureDirectoryExists(rootOut)) {
        err = L"无法创建剪贴板缓存目录: " + rootOut;
        return false;
    }
    return true;
}

static std::wstring BuildClipOutputPath(
    const std::wstring& batchDir,
    const std::wstring& inputPath,
    std::vector<std::wstring>& usedNames)
{
    size_t slash = inputPath.find_last_of(L"\\/");
    std::wstring fileName = (slash == std::wstring::npos) ? inputPath : inputPath.substr(slash + 1);
    size_t dot = fileName.find_last_of(L'.');
    std::wstring stem = (dot != std::wstring::npos && dot > 0) ? fileName.substr(0, dot) : fileName;
    if (stem.empty()) stem = L"image";

    auto isUsed = [&](const std::wstring& candidate) {
        for (const auto& existing : usedNames) {
            if (_wcsicmp(existing.c_str(), candidate.c_str()) == 0) return true;
        }
        return false;
    };

    std::wstring chosen = stem + L".jpg";
    for (int idx = 2; isUsed(chosen); ++idx) {
        chosen = stem + L"_" + std::to_wstring(idx) + L".jpg";
    }
    usedNames.push_back(chosen);
    return batchDir + L"\\" + chosen;
}

static void RemoveBatchDirectory(const std::wstring& dirPath) {
    WIN32_FIND_DATAW fd = {};
    std::wstring pattern = dirPath + L"\\*";
    HANDLE hFind = FindFirstFileW(pattern.c_str(), &fd);
    if (hFind != INVALID_HANDLE_VALUE) {
        do {
            if (wcscmp(fd.cFileName, L".") == 0 || wcscmp(fd.cFileName, L"..") == 0) continue;
            if ((fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0) {
                std::wstring filePath = dirPath + L"\\" + fd.cFileName;
                DeleteFileW(filePath.c_str());
            }
        } while (FindNextFileW(hFind, &fd));
        FindClose(hFind);
    }
    RemoveDirectoryW(dirPath.c_str());
}

static void CleanupOldClipBatches(const std::wstring& clipRoot, const std::wstring& keepDir) {
    struct BatchEntry {
        std::wstring path;
        ULONGLONG writeTime = 0;
    };
    std::vector<BatchEntry> entries;

    FILETIME nowFt = {};
    GetSystemTimeAsFileTime(&nowFt);
    ULARGE_INTEGER nowLi = {};
    nowLi.LowPart = nowFt.dwLowDateTime;
    nowLi.HighPart = nowFt.dwHighDateTime;
    constexpr ULONGLONG kSixHours100ns = 6ULL * 3600ULL * 10000000ULL;

    WIN32_FIND_DATAW fd = {};
    std::wstring pattern = clipRoot + L"\\batch_*";
    HANDLE hFind = FindFirstFileW(pattern.c_str(), &fd);
    if (hFind != INVALID_HANDLE_VALUE) {
        do {
            if ((fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0) continue;
            std::wstring full = clipRoot + L"\\" + fd.cFileName;
            if (_wcsicmp(full.c_str(), keepDir.c_str()) == 0) continue;
            ULARGE_INTEGER wt = {};
            wt.LowPart = fd.ftLastWriteTime.dwLowDateTime;
            wt.HighPart = fd.ftLastWriteTime.dwHighDateTime;
            entries.push_back({std::move(full), wt.QuadPart});
        } while (FindNextFileW(hFind, &fd));
        FindClose(hFind);
    }

    std::sort(entries.begin(), entries.end(), [](const BatchEntry& a, const BatchEntry& b) {
        return a.writeTime > b.writeTime;
    });

    for (size_t i = 0; i < entries.size(); ++i) {
        bool tooOld = (nowLi.QuadPart > entries[i].writeTime) &&
                      ((nowLi.QuadPart - entries[i].writeTime) > kSixHours100ns);
        bool tooMany = (i >= 19);
        if (tooOld || tooMany) {
            RemoveBatchDirectory(entries[i].path);
        }
    }
}

static bool AppendQueueFile(const std::wstring& queuePath, const std::vector<std::wstring>& paths) {
    HANDLE hFile = CreateFileW(
        queuePath.c_str(), FILE_APPEND_DATA, FILE_SHARE_READ,
        NULL, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (hFile == INVALID_HANDLE_VALUE) return false;
    bool ok = true;
    for (const auto& p : paths) {
        std::string line = WideToUtf8(p);
        if (line.empty()) continue;
        line.push_back('\n');
        DWORD written = 0;
        if (!WriteFile(hFile, line.data(), (DWORD)line.size(), &written, NULL) || written != line.size()) {
            ok = false;
            break;
        }
    }
    CloseHandle(hFile);
    return ok;
}

static std::vector<std::wstring> DrainQueueFile(const std::wstring& queuePath) {
    std::vector<std::wstring> result;
    HANDLE hFile = CreateFileW(
        queuePath.c_str(), GENERIC_READ, FILE_SHARE_READ,
        NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (hFile == INVALID_HANDLE_VALUE) return result;

    std::string raw;
    char buf[4096];
    DWORD got = 0;
    while (ReadFile(hFile, buf, sizeof(buf), &got, NULL) && got > 0) {
        raw.append(buf, got);
    }
    CloseHandle(hFile);
    DeleteFileW(queuePath.c_str());

    size_t pos = 0;
    while (pos < raw.size()) {
        size_t end = raw.find('\n', pos);
        if (end == std::string::npos) end = raw.size();
        std::string line = raw.substr(pos, end - pos);
        pos = (end < raw.size()) ? (end + 1) : end;
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (!line.empty()) {
            std::wstring w = Utf8ToWide(line);
            if (!w.empty()) result.push_back(std::move(w));
        }
    }
    return result;
}

static bool CopyFilesToClipboard(const std::vector<std::wstring>& paths, std::wstring& err) {
    if (paths.empty()) {
        err = L"没有可复制到剪贴板的 JPG 文件。";
        return false;
    }

    size_t charCount = 1; // Final double-NUL terminator
    for (const auto& p : paths) {
        charCount += p.size() + 1;
    }
    size_t dropBytes = sizeof(DROPFILES) + charCount * sizeof(WCHAR);

    HGLOBAL hDrop = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, dropBytes);
    if (!hDrop) {
        err = L"分配剪贴板内存失败。";
        return false;
    }
    auto* df = static_cast<DROPFILES*>(GlobalLock(hDrop));
    if (!df) {
        GlobalFree(hDrop);
        err = L"锁定剪贴板内存失败。";
        return false;
    }
    df->pFiles = sizeof(DROPFILES);
    df->fWide = TRUE;
    WCHAR* dst = reinterpret_cast<WCHAR*>(reinterpret_cast<BYTE*>(df) + sizeof(DROPFILES));
    for (const auto& p : paths) {
        memcpy(dst, p.data(), p.size() * sizeof(WCHAR));
        dst += p.size();
        *dst++ = L'\0';
    }
    *dst = L'\0';
    GlobalUnlock(hDrop);

    UINT cfDropEffect = RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT);
    HGLOBAL hEffect = NULL;
    if (cfDropEffect != 0) {
        hEffect = GlobalAlloc(GMEM_MOVEABLE, sizeof(DWORD));
        if (hEffect) {
            auto* effectPtr = static_cast<DWORD*>(GlobalLock(hEffect));
            if (effectPtr) {
                *effectPtr = 1u; // DROPEFFECT_COPY
                GlobalUnlock(hEffect);
            } else {
                GlobalFree(hEffect);
                hEffect = NULL;
            }
        }
    }

    HWND hwnd = CreateWindowExW(
        0, L"STATIC", L"", 0, 0, 0, 0, 0, HWND_MESSAGE, NULL, NULL, NULL);

    bool opened = false;
    for (int attempt = 0; attempt < 20; ++attempt) {
        if (OpenClipboard(hwnd)) {
            opened = true;
            break;
        }
        Sleep(25);
    }
    if (!opened) {
        if (hwnd) DestroyWindow(hwnd);
        if (hEffect) GlobalFree(hEffect);
        GlobalFree(hDrop);
        err = L"无法打开系统剪贴板（可能正被其他程序占用）。";
        return false;
    }

    bool ok = false;
    if (EmptyClipboard()) {
        if (SetClipboardData(CF_HDROP, hDrop) != NULL) {
            hDrop = NULL; // Ownership transferred to OS
            if (cfDropEffect != 0 && hEffect != NULL) {
                if (SetClipboardData(cfDropEffect, hEffect) != NULL) {
                    hEffect = NULL; // Ownership transferred to OS
                }
            }
            ok = true;
        } else {
            err = L"写入剪贴板文件列表失败。";
        }
    } else {
        err = L"清空剪贴板失败。";
    }

    CloseClipboard();
    if (hwnd) DestroyWindow(hwnd);
    if (hEffect) GlobalFree(hEffect);
    if (hDrop) GlobalFree(hDrop);
    return ok;
}

static bool ExportOneFile(
    IWICImagingFactory* factory,
    const std::wstring& inputPath,
    const std::wstring& outputPath,
    const ExportOptions& opt,
    bool notifyShell,
    std::wstring& err)
{
    std::vector<uint8_t> raw;
    if (!ReadWholeFile(inputPath, raw, err)) {
        return false;
    }

    DecodedGuard decoded;
    int32_t rc = heif_wic_decode_ex(
        raw.data(), raw.size(), opt.toneMap, HEIF_GAMUT_SRGB, &decoded.data);
    raw.clear();
    raw.shrink_to_fit();

    if (rc != 0 || !decoded.data.bgra_ptr || decoded.data.width == 0 || decoded.data.height == 0) {
        WCHAR buf[128];
        swprintf(buf, 128, L"解码失败 (code=%d): ", rc);
        err = std::wstring(buf) + inputPath;
        return false;
    }

    auto* srcBitmap = new (std::nothrow) DecodedSource(decoded);
    if (!srcBitmap) {
        err = L"创建 WIC 位图失败。";
        return false;
    }
    const auto& image = srcBitmap->image();
    HRESULT hr = S_OK;
    IWICBitmapSource* encodeSource = srcBitmap;
    IWICBitmapScaler* scaler = NULL;

    UINT dstW = image.width;
    UINT dstH = image.height;
    bool needScale = false;
    if (opt.maxEdge > 0) {
        UINT longEdge = (image.width >= image.height) ? image.width : image.height;
        if (longEdge > opt.maxEdge) {
            dstW = (UINT)(((uint64_t)image.width * opt.maxEdge + longEdge / 2) / longEdge);
            dstH = (UINT)(((uint64_t)image.height * opt.maxEdge + longEdge / 2) / longEdge);
            needScale = true;
        }
    } else if (opt.scalePercent != 100) {
        dstW = (UINT)(((uint64_t)image.width * opt.scalePercent + 50) / 100);
        dstH = (UINT)(((uint64_t)image.height * opt.scalePercent + 50) / 100);
        needScale = true;
    }

    if (needScale) {
        if (dstW == 0) dstW = 1;
        if (dstH == 0) dstH = 1;

        hr = factory->CreateBitmapScaler(&scaler);
        if (SUCCEEDED(hr)) {
            hr = scaler->Initialize(srcBitmap, dstW, dstH, WICBitmapInterpolationModeFant);
        }
        if (FAILED(hr)) {
            if (scaler) scaler->Release();
            srcBitmap->Release();
            err = L"初始化缩放器失败。";
            return false;
        }
        encodeSource = scaler;
    }

    IWICStream* stream = NULL;
    IWICBitmapEncoder* encoder = NULL;
    IWICBitmapFrameEncode* frame = NULL;
    IPropertyBag2* props = NULL;
    IWICColorContext* colorCtx = NULL;

    bool ok = false;
    do {
        hr = factory->CreateStream(&stream);
        if (FAILED(hr)) { err = L"创建输出流失败。"; break; }

        hr = stream->InitializeFromFilename(outputPath.c_str(), GENERIC_WRITE);
        if (FAILED(hr)) { err = L"无法创建输出文件: " + outputPath; break; }

        hr = factory->CreateEncoder(GUID_ContainerFormatJpeg, NULL, &encoder);
        if (FAILED(hr)) { err = L"创建 WIC JPEG 编码器失败。"; break; }

        hr = encoder->Initialize(stream, WICBitmapEncoderNoCache);
        if (FAILED(hr)) { err = L"初始化 JPEG 编码器失败。"; break; }

        hr = encoder->CreateNewFrame(&frame, &props);
        if (FAILED(hr)) { err = L"创建 JPEG 帧失败。"; break; }

        if (props) {
            PROPBAG2 optQuality = {};
            optQuality.pstrName = const_cast<LPOLESTR>(L"ImageQuality");
            VARIANT varQuality;
            VariantInit(&varQuality);
            varQuality.vt = VT_R4;
            varQuality.fltVal = opt.jpegQuality;
            props->Write(1, &optQuality, &varQuality);
        }

        hr = frame->Initialize(props);
        if (FAILED(hr)) { err = L"初始化 JPEG 帧失败。"; break; }

        if (image.icc_ptr && image.icc_len > 0) {
            if (SUCCEEDED(factory->CreateColorContext(&colorCtx))) {
                if (SUCCEEDED(colorCtx->InitializeFromMemory(
                        image.icc_ptr, (UINT)image.icc_len))) {
                    frame->SetColorContexts(1, &colorCtx);
                }
            }
        }

        WICPixelFormatGUID outFmt = GUID_WICPixelFormat24bppBGR;
        frame->SetPixelFormat(&outFmt);

        hr = frame->WriteSource(encodeSource, NULL);
        if (FAILED(hr)) { err = L"写入 JPEG 像素失败。"; break; }

        hr = frame->Commit();
        if (FAILED(hr)) { err = L"提交 JPEG 帧失败。"; break; }

        hr = encoder->Commit();
        if (FAILED(hr)) { err = L"完成 JPEG 编码失败。"; break; }

        ok = true;
    } while (false);

    if (colorCtx) colorCtx->Release();
    if (props) props->Release();
    if (frame) frame->Release();
    if (encoder) encoder->Release();
    if (stream) stream->Release();
    if (scaler) scaler->Release();
    srcBitmap->Release();

    if (!ok) {
        DeleteFileW(outputPath.c_str());
        return false;
    }

    if (notifyShell) {
        SHChangeNotify(SHCNE_CREATE, SHCNF_PATHW, outputPath.c_str(), NULL);
    }
    return true;
}

static bool ParseArgs(int argc, LPWSTR* argv, ExportOptions& opt, std::wstring& err) {
    for (int i = 1; i < argc; ++i) {
        std::wstring a = argv[i];
        if (a == L"--tonemap" || a == L"-t") {
            if (i + 1 >= argc) { err = L"缺少 --tonemap 参数。"; return false; }
            std::wstring v = argv[++i];
            if (_wcsicmp(v.c_str(), L"bt2100") == 0 || _wcsicmp(v.c_str(), L"bt.2100") == 0 ||
                _wcsicmp(v.c_str(), L"reinhard") == 0) {
                opt.toneMap = HEIF_TONEMAP_BT2100;
            } else if (_wcsicmp(v.c_str(), L"aces") == 0 || _wcsicmp(v.c_str(), L"aces-filmic") == 0) {
                opt.toneMap = HEIF_TONEMAP_ACES_FILMIC;
            } else {
                err = L"未知的色调映射模式: " + v;
                return false;
            }
        } else if (a == L"--scale" || a == L"-s") {
            if (i + 1 >= argc) { err = L"缺少 --scale 参数。"; return false; }
            int s = _wtoi(argv[++i]);
            if (s != 100 && s != 50 && s != 25) {
                err = L"--scale 仅支持 100、50 或 25。";
                return false;
            }
            opt.scalePercent = (uint32_t)s;
        } else if (a == L"--max-edge" || a == L"-m") {
            if (i + 1 >= argc) { err = L"缺少 --max-edge 参数。"; return false; }
            int m = _wtoi(argv[++i]);
            if (m < 256 || m > 16384) {
                err = L"--max-edge 需在 256 到 16384 像素之间。";
                return false;
            }
            opt.maxEdge = (uint32_t)m;
        } else if (a == L"--quality" || a == L"-q") {
            if (i + 1 >= argc) { err = L"缺少 --quality 参数。"; return false; }
            int q = _wtoi(argv[++i]);
            if (q < 10) q = 10;
            if (q > 100) q = 100;
            opt.jpegQuality = (float)q / 100.0f;
        } else if (a == L"--output" || a == L"-o") {
            if (i + 1 >= argc) { err = L"缺少 --output 参数。"; return false; }
            opt.explicitOutput = argv[++i];
        } else if (a == L"--clipboard" || a == L"-c") {
            opt.toClipboard = true;
        } else if (a == L"--quiet") {
            opt.quiet = true;
        } else if (a == L"--register-menu") {
            opt.registerMenu = true;
        } else if (a == L"--unregister-menu") {
            opt.unregisterMenu = true;
        } else if (!a.empty() && a[0] == L'-') {
            err = L"未知选项: " + a;
            return false;
        } else {
            opt.inputs.push_back(a);
        }
    }
    if (opt.registerMenu || opt.unregisterMenu) {
        return true;
    }
    if (opt.inputs.empty()) {
        err = L"用法: heif_export.exe [--clipboard] --tonemap <bt2100|aces> [--scale <100|50|25> | --max-edge <px>] [--quality 92] [--output out.jpg] <file.HIF>";
        return false;
    }
    if (opt.toClipboard && !opt.explicitOutput.empty()) {
        err = L"--clipboard 不能与 --output 同时使用。";
        return false;
    }
    if (!opt.explicitOutput.empty() && opt.inputs.size() > 1) {
        err = L"--output 只能用于单个输入文件。";
        return false;
    }
    return true;
}

static LSTATUS SetRegStr(HKEY hKey, const WCHAR* name, const WCHAR* val) {
    DWORD cb = (DWORD)((wcslen(val) + 1) * sizeof(WCHAR));
    return RegSetValueExW(hKey, name, 0, REG_SZ, (const BYTE*)val, cb);
}

static LSTATUS SetRegDword(HKEY hKey, const WCHAR* name, DWORD val) {
    return RegSetValueExW(hKey, name, 0, REG_DWORD, (const BYTE*)&val, sizeof(DWORD));
}

static bool RegisterContextMenu(std::wstring& err) {
    WCHAR exePath[MAX_PATH] = {};
    if (GetModuleFileNameW(NULL, exePath, MAX_PATH) == 0) {
        err = L"获取 heif_export.exe 路径失败。";
        return false;
    }

    struct MenuItemDef {
        const WCHAR* key;
        const WCHAR* label;
        const WCHAR* args;
        bool sepBefore;
    };
    const MenuItemDef copyItems[] = {
        { L"01_bt2100_100",  L"\u539F\u56FE (100%)",                   L"--clipboard --tonemap bt2100 --scale 100",     false },
        { L"02_bt2100_2560", L"\u5C0F\u56FE (\u957F\u8FB9 2560px)",    L"--clipboard --tonemap bt2100 --max-edge 2560", false },
    };
    const MenuItemDef exportItems[] = {
        { L"01_bt2100_100", L"BT.2100 - \u539F\u56FE (100%)",    L"--tonemap bt2100 --scale 100", false },
        { L"02_bt2100_050", L"BT.2100 - 50%",                     L"--tonemap bt2100 --scale 50",  false },
        { L"03_bt2100_025", L"BT.2100 - 25%",                     L"--tonemap bt2100 --scale 25",  false },
        { L"04_aces_100",   L"ACES Filmic - \u539F\u56FE (100%)", L"--tonemap aces --scale 100",   true  },
        { L"05_aces_050",   L"ACES Filmic - 50%",                 L"--tonemap aces --scale 50",    false },
        { L"06_aces_025",   L"ACES Filmic - 25%",                 L"--tonemap aces --scale 25",    false },
    };

    auto registerSubmenu = [&](const WCHAR* ext, const WCHAR* keyName, const WCHAR* verbLabel,
                               const MenuItemDef* items, size_t itemCount) -> bool {
        std::wstring rootPath = std::wstring(L"SOFTWARE\\Classes\\SystemFileAssociations\\") + ext + L"\\shell\\" + keyName;
        RegDeleteTreeW(HKEY_LOCAL_MACHINE, rootPath.c_str());

        HKEY hRoot = NULL;
        LSTATUS s = RegCreateKeyExW(HKEY_LOCAL_MACHINE, rootPath.c_str(), 0, NULL, 0, KEY_WRITE, NULL, &hRoot, NULL);
        if (s != ERROR_SUCCESS) {
            err = L"写入注册表失败（请使用管理员权限运行）。";
            return false;
        }
        SetRegStr(hRoot, L"MUIVerb", verbLabel);
        SetRegStr(hRoot, L"SubCommands", L"");
        SetRegStr(hRoot, L"Icon", L"imageres.dll,-72");
        RegCloseKey(hRoot);

        for (size_t idx = 0; idx < itemCount; ++idx) {
            const auto& it = items[idx];
            std::wstring itemPath = rootPath + L"\\shell\\" + it.key;
            std::wstring cmdPath = itemPath + L"\\command";

            HKEY hItem = NULL;
            s = RegCreateKeyExW(HKEY_LOCAL_MACHINE, itemPath.c_str(), 0, NULL, 0, KEY_WRITE, NULL, &hItem, NULL);
            if (s != ERROR_SUCCESS) {
                err = L"写入子菜单注册表项失败。";
                return false;
            }
            SetRegStr(hItem, L"MUIVerb", it.label);
            if (it.sepBefore) {
                SetRegDword(hItem, L"CommandFlags", 0x20); // ECF_SEPARATORBEFORE
            }
            RegCloseKey(hItem);

            HKEY hCmd = NULL;
            s = RegCreateKeyExW(HKEY_LOCAL_MACHINE, cmdPath.c_str(), 0, NULL, 0, KEY_WRITE, NULL, &hCmd, NULL);
            if (s != ERROR_SUCCESS) {
                err = L"写入子菜单命令失败。";
                return false;
            }
            std::wstring cmdLine = std::wstring(L"\"") + exePath + L"\" " + it.args + L" \"%1\"";
            SetRegStr(hCmd, NULL, cmdLine.c_str());
            RegCloseKey(hCmd);
        }
        return true;
    };

    const WCHAR* exts[] = { L".hif", L".heif", L".heic" };
    for (const WCHAR* ext : exts) {
        if (!registerSubmenu(ext, L"SonyHifCopyJpg", L"\u590D\u5236\u4E3A JPG",
                             copyItems, sizeof(copyItems) / sizeof(copyItems[0]))) {
            return false;
        }
        if (!registerSubmenu(ext, L"SonyHifExportJpg", L"\u5BFC\u51FA\u4E3A sRGB JPG",
                             exportItems, sizeof(exportItems) / sizeof(exportItems[0]))) {
            return false;
        }
    }

    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, NULL, NULL);
    return true;
}

static bool UnregisterContextMenu(std::wstring& err) {
    const WCHAR* exts[] = { L".hif", L".heif", L".heic" };
    const WCHAR* keys[] = { L"SonyHifCopyJpg", L"SonyHifExportJpg" };
    for (const WCHAR* ext : exts) {
        for (const WCHAR* key : keys) {
            std::wstring rootPath = std::wstring(L"SOFTWARE\\Classes\\SystemFileAssociations\\") + ext + L"\\shell\\" + key;
            LSTATUS s = RegDeleteTreeW(HKEY_LOCAL_MACHINE, rootPath.c_str());
            if (s != ERROR_SUCCESS && s != ERROR_FILE_NOT_FOUND) {
                err = L"删除右键菜单注册表项失败（请使用管理员权限运行）。";
                return false;
            }
        }
    }
    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, NULL, NULL);
    return true;
}

static void ReportError(const std::wstring& msg, bool quiet) {
    if (quiet) return;
    if (AttachConsole(ATTACH_PARENT_PROCESS)) {
        FILE* f = NULL;
        freopen_s(&f, "CONERR$", "w", stderr);
        fwprintf(stderr, L"[heif_export] %ls\n", msg.c_str());
        FreeConsole();
    } else {
        MessageBoxW(NULL, msg.c_str(), L"Sony HIF 导出 JPG 失败", MB_OK | MB_ICONERROR);
    }
}

int WINAPI wWinMain(HINSTANCE, HINSTANCE, LPWSTR, int) {
    int argc = 0;
    LPWSTR* argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (!argv) return 1;

    ExportOptions opt;
    std::wstring err;
    if (!ParseArgs(argc, argv, opt, err)) {
        LocalFree(argv);
        ReportError(err, opt.quiet);
        return 2;
    }
    LocalFree(argv);

    if (opt.registerMenu) {
        std::wstring regErr;
        if (!RegisterContextMenu(regErr)) {
            ReportError(regErr, opt.quiet);
            return 6;
        }
        return 0;
    }
    if (opt.unregisterMenu) {
        std::wstring regErr;
        if (!UnregisterContextMenu(regErr)) {
            ReportError(regErr, opt.quiet);
            return 7;
        }
        return 0;
    }

    HRESULT hr = CoInitializeEx(NULL, COINIT_MULTITHREADED);
    if (FAILED(hr)) {
        ReportError(L"COM 初始化失败。", opt.quiet);
        return 3;
    }

    IWICImagingFactory* factory = NULL;
    hr = CoCreateInstance(
        CLSID_WICImagingFactory, NULL, CLSCTX_INPROC_SERVER,
        IID_PPV_ARGS(&factory));
    if (FAILED(hr) || !factory) {
        CoUninitialize();
        ReportError(L"无法创建 WIC 工厂实例。", opt.quiet);
        return 4;
    }

    int failures = 0;
    std::wstring firstErr;

    if (opt.toClipboard) {
        std::wstring clipRoot;
        if (!GetClipCacheRoot(clipRoot, firstErr)) {
            factory->Release();
            CoUninitialize();
            ReportError(firstErr, opt.quiet);
            return 5;
        }

        int qInt = (int)(opt.jpegQuality * 100.0f + 0.5f);
        std::wstring batchKey = L"t" + std::to_wstring(opt.toneMap) +
            L"_s" + std::to_wstring(opt.scalePercent) +
            L"_m" + std::to_wstring(opt.maxEdge) +
            L"_q" + std::to_wstring(qInt);
        std::wstring queueMutexName = L"Local\\CustomHeifWicClipQueue_" + batchKey;
        std::wstring leaderMutexName = L"Local\\CustomHeifWicClipLeader_" + batchKey;
        std::wstring queueFilePath = clipRoot + L"\\queue_" + batchKey + L".txt";

        HANDLE hLeader = NULL;
        bool isLeader = false;
        {
            MutexGuard qLock(queueMutexName.c_str());
            hLeader = CreateMutexW(NULL, FALSE, leaderMutexName.c_str());
            if (hLeader) {
                DWORD wr = WaitForSingleObject(hLeader, 0);
                if (wr == WAIT_OBJECT_0 || wr == WAIT_ABANDONED) {
                    isLeader = true;
                    DeleteFileW(queueFilePath.c_str());
                } else {
                    AppendQueueFile(queueFilePath, opt.inputs);
                }
            } else {
                isLeader = true;
            }
        }

        if (!isLeader) {
            if (hLeader) CloseHandle(hLeader);
            factory->Release();
            CoUninitialize();
            return 0;
        }

        std::wstring batchDir = clipRoot + L"\\batch_" +
            std::to_wstring(GetTickCount64()) + L"_" +
            std::to_wstring(GetCurrentProcessId());
        if (!EnsureDirectoryExists(batchDir)) {
            if (hLeader) {
                ReleaseMutex(hLeader);
                CloseHandle(hLeader);
            }
            factory->Release();
            CoUninitialize();
            ReportError(L"无法创建临时批次目录: " + batchDir, opt.quiet);
            return 5;
        }

        std::vector<std::wstring> worklist = opt.inputs;
        std::vector<std::wstring> usedNames;
        std::vector<std::wstring> outputs;
        size_t idx = 0;
        ULONGLONG lastActivityTick = GetTickCount64();

        while (true) {
            while (idx < worklist.size()) {
                std::wstring outPath = BuildClipOutputPath(batchDir, worklist[idx], usedNames);
                std::wstring oneErr;
                bool exported = false;
                {
                    MutexGuard exportLock(L"Local\\CustomHeifWicExportMutex");
                    exported = ExportOneFile(factory, worklist[idx], outPath, opt, false, oneErr);
                }
                if (exported) {
                    outputs.push_back(std::move(outPath));
                } else {
                    failures++;
                    if (firstErr.empty()) firstErr = oneErr;
                }
                idx++;
            }

            DWORD sleepMs = 0;
            bool done = false;
            {
                MutexGuard qLock(queueMutexName.c_str());
                std::vector<std::wstring> more = DrainQueueFile(queueFilePath);
                if (!more.empty()) {
                    for (auto& p : more) worklist.push_back(std::move(p));
                    lastActivityTick = GetTickCount64();
                } else {
                    ULONGLONG now = GetTickCount64();
                    constexpr ULONGLONG kSettleMs = 180;
                    if (now >= lastActivityTick && (now - lastActivityTick) < kSettleMs) {
                        sleepMs = (DWORD)(kSettleMs - (now - lastActivityTick));
                    } else {
                        if (hLeader) {
                            ReleaseMutex(hLeader);
                            CloseHandle(hLeader);
                            hLeader = NULL;
                        }
                        done = true;
                    }
                }
            }
            if (done) break;
            if (sleepMs > 0) Sleep(sleepMs);
        }

        if (!outputs.empty()) {
            std::wstring clipErr;
            if (!CopyFilesToClipboard(outputs, clipErr)) {
                failures++;
                if (firstErr.empty()) firstErr = clipErr;
            }
        } else {
            RemoveBatchDirectory(batchDir);
        }
        CleanupOldClipBatches(clipRoot, batchDir);
    } else {
        // Serialize multi-select Explorer launches so Rayon worker pools do not thrash CPU/RAM.
        MutexGuard lock(L"Local\\CustomHeifWicExportMutex");

        for (const auto& inputPath : opt.inputs) {
            std::wstring outputPath = opt.explicitOutput.empty()
                ? BuildDefaultOutputPath(inputPath, opt)
                : opt.explicitOutput;
            std::wstring oneErr;
            if (!ExportOneFile(factory, inputPath, outputPath, opt, true, oneErr)) {
                failures++;
                if (firstErr.empty()) firstErr = oneErr;
            }
        }
    }

    factory->Release();
    CoUninitialize();

    if (failures > 0) {
        ReportError(firstErr, opt.quiet);
        return 5;
    }
    return 0;
}
