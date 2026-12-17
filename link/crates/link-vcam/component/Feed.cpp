// Pictures from the signed-in user's own Evani.Link agent: see Feed.h. Evani.Link's own code.
#include "pch.h"
#include "Feed.h"

namespace evcam {

namespace {

constexpr wchar_t kPipePrefix[] = L"\\\\.\\pipe\\EvaniLink.Camera.";
constexpr wchar_t kValuePipe[] = L"EvaniLinkPipe";
constexpr wchar_t kValueOwner[] = L"EvaniLinkOwner";

// 5 x 7 block letters, one byte a row, bit 4 the leftmost pixel.
const uint8_t kGlyphs[26][7] = {
    {0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11}, // A
    {0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E}, // B
    {0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E}, // C
    {0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E}, // D
    {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F}, // E
    {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10}, // F
    {0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F}, // G
    {0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11}, // H
    {0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E}, // I
    {0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C}, // J
    {0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11}, // K
    {0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F}, // L
    {0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11}, // M
    {0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11}, // N
    {0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E}, // O
    {0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10}, // P
    {0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D}, // Q
    {0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11}, // R
    {0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E}, // S
    {0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04}, // T
    {0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E}, // U
    {0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04}, // V
    {0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A}, // W
    {0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11}, // X
    {0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04}, // Y
    {0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F}, // Z
};

// Two lines at most for each status.
const char* const kStatusText[StatusCount][2] = {
    {"NO SIGNAL", ""},                       // Live with no picture yet
    {"NO SIGNAL", ""},                       // NoSignal
    {"BLOCKED BY WINDOWS", "CAMERA PRIVACY"}, // Blocked
    {"CAMERA IN USE", "ON THE OTHER PC"},    // Busy
    {"CAMERA SWITCHED OFF", ""},             // Off
};

constexpr int kScale = 8;           // each glyph pixel is 8 x 8
constexpr int kAdvance = 6 * kScale; // 5 pixels and a gap
constexpr uint8_t kBackY = 40, kTextY = 235;

void DrawLine(std::vector<uint8_t>& nv12, const char* text, int top)
{
    const int n = static_cast<int>(std::strlen(text));
    if (!n)
        return;
    const int width = n * kAdvance - kScale;
    int x0 = (static_cast<int>(kWidth) - width) / 2;
    if (x0 < 0)
        x0 = 0;
    for (int i = 0; i < n; i++) {
        const char c = text[i];
        if (c < 'A' || c > 'Z')
            continue;
        const uint8_t* g = kGlyphs[c - 'A'];
        for (int row = 0; row < 7; row++) {
            for (int col = 0; col < 5; col++) {
                if (!(g[row] & (0x10 >> col)))
                    continue;
                for (int dy = 0; dy < kScale; dy++) {
                    const int y = top + row * kScale + dy;
                    const int x = x0 + i * kAdvance + col * kScale;
                    if (y < 0 || y >= static_cast<int>(kHeight) || x < 0 || x + kScale > static_cast<int>(kWidth))
                        continue;
                    std::memset(&nv12[static_cast<size_t>(y) * kWidth + x], kTextY, kScale);
                }
            }
        }
    }
}

bool AllDigits(const std::wstring& s, size_t from)
{
    for (size_t i = from; i < s.size(); i++)
        if (s[i] < L'0' || s[i] > L'9')
            return false;
    return from < s.size();
}

bool ReadValue(HKEY key, const wchar_t* name, std::wstring& out)
{
    wchar_t buf[256] = {};
    DWORD type = 0, size = sizeof(buf) - sizeof(wchar_t);
    if (RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<BYTE*>(buf), &size) != ERROR_SUCCESS || type != REG_SZ)
        return false;
    buf[size / sizeof(wchar_t)] = 0;
    out.assign(buf);
    while (!out.empty() && out.back() == 0)
        out.pop_back();
    return true;
}

} // namespace

bool PipeNameValid(const std::wstring& name)
{
    const size_t prefix = (sizeof(kPipePrefix) / sizeof(wchar_t)) - 1;
    if (name.size() != prefix + 32 || name.compare(0, prefix, kPipePrefix) != 0)
        return false;
    for (size_t i = prefix; i < name.size(); i++) {
        const wchar_t c = name[i];
        if (!((c >= L'0' && c <= L'9') || (c >= L'a' && c <= L'f')))
            return false;
    }
    return true;
}

bool SidValid(const std::wstring& sid)
{
    if (sid.size() < 8 || sid.size() > 184 || sid.compare(0, 4, L"S-1-") != 0)
        return false;
    // Digits separated by single dashes after "S-1-".
    bool lastDash = true;
    for (size_t i = 4; i < sid.size(); i++) {
        const wchar_t c = sid[i];
        if (c == L'-') {
            if (lastDash)
                return false;
            lastDash = true;
        } else if (c >= L'0' && c <= L'9') {
            lastDash = false;
        } else {
            return false;
        }
    }
    return !lastDash && AllDigits(sid, sid.size() - 1);
}

bool ReadWhere(const wchar_t* symbolicLink, Where& out)
{
    if (!symbolicLink || !*symbolicLink)
        return false;
    HKEY key = nullptr;
    if (CM_Open_Device_Interface_KeyW(symbolicLink, KEY_READ, RegDisposition_OpenExisting, &key, 0) != CR_SUCCESS)
        return false;
    Where w;
    const bool ok = ReadValue(key, kValuePipe, w.pipe) && ReadValue(key, kValueOwner, w.owner_sid);
    RegCloseKey(key);
    if (!ok || !PipeNameValid(w.pipe) || !SidValid(w.owner_sid))
        return false;
    out = w;
    return true;
}

bool HeaderValid(const Header& h)
{
    if (h.magic != kMagic || h.version != kVersion)
        return false;
    switch (h.kind) {
    case KindFrame:
        return h.width == kWidth && h.height == kHeight && h.len == kFrameBytes;
    case KindStatus:
        return h.len == 0 && h.status < StatusCount;
    default:
        return false;
    }
}

void DrawStatus(uint32_t status, std::vector<uint8_t>& nv12)
{
    nv12.resize(kFrameBytes);
    std::memset(nv12.data(), kBackY, static_cast<size_t>(kWidth) * kHeight);
    std::memset(nv12.data() + static_cast<size_t>(kWidth) * kHeight, 128, static_cast<size_t>(kWidth) * kHeight / 2);
    if (status >= StatusCount)
        status = StatusNoSignal;
    const char* l1 = kStatusText[status][0];
    const char* l2 = kStatusText[status][1];
    const int lineH = 7 * kScale;
    const int gap = 3 * kScale;
    const int total = *l2 ? 2 * lineH + gap : lineH;
    const int top = (static_cast<int>(kHeight) - total) / 2;
    DrawLine(nv12, l1, top);
    if (*l2)
        DrawLine(nv12, l2, top + lineH + gap);
}

Feed::Feed()
{
    _frame.resize(kFrameBytes);
    _incoming.resize(kFrameBytes);
    _stop = CreateEventW(nullptr, TRUE, FALSE, nullptr);
}

Feed::~Feed()
{
    Stop();
    if (_stop)
        CloseHandle(_stop);
}

void Feed::SetWhere(const Where& w)
{
    std::lock_guard<std::mutex> g(_lock);
    _where = w;
}

void Feed::Start()
{
    if (_running.exchange(true))
        return;
    ResetEvent(_stop);
    {
        std::lock_guard<std::mutex> g(_lock);
        _haveFrame = false;
        _status = StatusNoSignal;
    }
    _thread = std::thread([this] { Run(); });
}

void Feed::Stop()
{
    if (!_running.exchange(false))
        return;
    SetEvent(_stop);
    if (_thread.joinable())
        _thread.join();
    std::lock_guard<std::mutex> g(_lock);
    _haveFrame = false;
    _status = StatusNoSignal;
}

void Feed::Run()
{
    while (_running) {
        Where where;
        {
            std::lock_guard<std::mutex> g(_lock);
            where = _where;
        }
        HANDLE pipe = INVALID_HANDLE_VALUE;
        if (PipeNameValid(where.pipe) && SidValid(where.owner_sid)) {
            // Identification only: the agent may learn who connects, never act as this service.
            pipe = CreateFileW(where.pipe.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING,
                               FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
        }
        if (pipe != INVALID_HANDLE_VALUE) {
            if (ServerIsOwner(pipe)) {
                EVCAM_DIAG(L"connected to the agent");
                Session(pipe);
            } else {
                EVCAM_DIAG(L"the pipe isn't the user's own: refused");
            }
            CloseHandle(pipe);
            std::lock_guard<std::mutex> g(_lock);
            _haveFrame = false;
            if (_status == StatusLive)
                _status = StatusNoSignal;
        }
        // Not there (the agent isn't running) or gone: try again in a second while open.
        if (WaitForSingleObject(_stop, 1000) == WAIT_OBJECT_0)
            break;
    }
}

bool Feed::ServerIsOwner(HANDLE pipe)
{
    PSID owner = nullptr;
    PSECURITY_DESCRIPTOR sd = nullptr;
    if (GetSecurityInfo(pipe, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, &owner, nullptr, nullptr, nullptr, &sd) != ERROR_SUCCESS)
        return false;
    bool ok = false;
    LPWSTR text = nullptr;
    if (owner && IsValidSid(owner) && ConvertSidToStringSidW(owner, &text)) {
        std::wstring want;
        {
            std::lock_guard<std::mutex> g(_lock);
            want = _where.owner_sid;
        }
        ok = !want.empty() && _wcsicmp(text, want.c_str()) == 0;
        LocalFree(text);
    }
    LocalFree(sd);
    return ok;
}

bool Feed::ReadExact(HANDLE pipe, void* buf, DWORD n)
{
    auto* p = static_cast<uint8_t*>(buf);
    DWORD done = 0;
    OVERLAPPED ov = {};
    ov.hEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!ov.hEvent)
        return false;
    bool ok = true;
    while (done < n && ok) {
        ResetEvent(ov.hEvent);
        DWORD got = 0;
        if (!ReadFile(pipe, p + done, n - done, &got, &ov)) {
            const DWORD err = GetLastError();
            if (err == ERROR_IO_PENDING) {
                HANDLE waits[2] = {ov.hEvent, _stop};
                const DWORD w = WaitForMultipleObjects(2, waits, FALSE, 5000);
                if (w != WAIT_OBJECT_0) {
                    CancelIoEx(pipe, &ov);
                    GetOverlappedResult(pipe, &ov, &got, TRUE);
                    ok = false;
                    break;
                }
                if (!GetOverlappedResult(pipe, &ov, &got, FALSE)) {
                    ok = GetLastError() == ERROR_MORE_DATA;
                }
            } else if (err != ERROR_MORE_DATA) {
                ok = false;
                break;
            }
        }
        if (ok && got == 0) {
            ok = false;
            break;
        }
        done += got;
    }
    CloseHandle(ov.hEvent);
    return ok && done == n;
}

bool Feed::WriteHeader(HANDLE pipe, uint16_t kind)
{
    Header h = {};
    h.magic = kMagic;
    h.version = kVersion;
    h.kind = kind;
    OVERLAPPED ov = {};
    ov.hEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!ov.hEvent)
        return false;
    DWORD put = 0;
    bool ok = WriteFile(pipe, &h, sizeof(h), &put, &ov) != FALSE;
    if (!ok && GetLastError() == ERROR_IO_PENDING) {
        ok = WaitForSingleObject(ov.hEvent, 2000) == WAIT_OBJECT_0 && GetOverlappedResult(pipe, &ov, &put, FALSE);
        if (!ok) {
            CancelIoEx(pipe, &ov);
            GetOverlappedResult(pipe, &ov, &put, TRUE);
        }
    }
    CloseHandle(ov.hEvent);
    return ok && put == sizeof(h);
}

bool Feed::Session(HANDLE pipe)
{
    if (!WriteHeader(pipe, KindStart))
        return false;
    while (_running) {
        Header h = {};
        if (!ReadExact(pipe, &h, sizeof(h)) || !HeaderValid(h)) {
            EVCAM_DIAG(L"a message from the agent was refused or the pipe ended");
            break;
        }
        if (h.kind == KindStatus) {
            std::lock_guard<std::mutex> g(_lock);
            _status = h.status;
            if (h.status != StatusLive)
                _haveFrame = false;
            continue;
        }
        if (!ReadExact(pipe, _incoming.data(), kFrameBytes))
            break;
        std::lock_guard<std::mutex> g(_lock);
        _frame.swap(_incoming);
        _haveFrame = true;
        _frameTick = GetTickCount64();
        _status = StatusLive;
    }
    if (!_running)
        WriteHeader(pipe, KindStop);
    return true;
}

void Feed::Newest(std::vector<uint8_t>& out)
{
    std::lock_guard<std::mutex> g(_lock);
    const bool fresh = _haveFrame && _status == StatusLive && GetTickCount64() - _frameTick < kStaleMs;
    if (fresh) {
        out.assign(_frame.begin(), _frame.end());
        return;
    }
    DrawStatus(_status == StatusLive ? StatusNoSignal : _status, out);
}

HRESULT Feed::FillNV12(BYTE* scan0, LONG pitch, DWORD length)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, scan0);
    const LONG abs = pitch < 0 ? -pitch : pitch;
    EVCAM_RETURN_HR_IF(E_INVALIDARG, abs < static_cast<LONG>(kWidth));
    EVCAM_RETURN_HR_IF(E_INVALIDARG, static_cast<uint64_t>(abs) * kHeight * 3 / 2 > length);
    Newest(_pic);
    const uint8_t* src = _pic.data();
    for (uint32_t y = 0; y < kHeight; y++)
        std::memcpy(scan0 + static_cast<ptrdiff_t>(y) * pitch, src + static_cast<size_t>(y) * kWidth, kWidth);
    BYTE* uv = scan0 + static_cast<ptrdiff_t>(kHeight) * pitch;
    const uint8_t* suv = src + static_cast<size_t>(kWidth) * kHeight;
    for (uint32_t y = 0; y < kHeight / 2; y++)
        std::memcpy(uv + static_cast<ptrdiff_t>(y) * pitch, suv + static_cast<size_t>(y) * kWidth, kWidth);
    return S_OK;
}

HRESULT Feed::FillRGB32(BYTE* scan0, LONG pitch, DWORD length)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, scan0);
    const LONG abs = pitch < 0 ? -pitch : pitch;
    EVCAM_RETURN_HR_IF(E_INVALIDARG, abs < static_cast<LONG>(kWidth * 4));
    EVCAM_RETURN_HR_IF(E_INVALIDARG, static_cast<uint64_t>(abs) * kHeight > length);
    Newest(_pic);
    const uint8_t* yp = _pic.data();
    const uint8_t* uvp = yp + static_cast<size_t>(kWidth) * kHeight;
    auto clip = [](int v) -> BYTE { return static_cast<BYTE>(v < 0 ? 0 : v > 255 ? 255 : v); };
    for (uint32_t y = 0; y < kHeight; y++) {
        BYTE* row = scan0 + static_cast<ptrdiff_t>(y) * pitch;
        const uint8_t* yr = yp + static_cast<size_t>(y) * kWidth;
        const uint8_t* uvr = uvp + static_cast<size_t>(y / 2) * kWidth;
        for (uint32_t x = 0; x < kWidth; x++) {
            // BT.601, studio range (what the decoder gives).
            const int c = static_cast<int>(yr[x]) - 16;
            const int d = static_cast<int>(uvr[x & ~1u]) - 128;
            const int e = static_cast<int>(uvr[x | 1u]) - 128;
            row[x * 4 + 0] = clip((298 * c + 516 * d + 128) >> 8);
            row[x * 4 + 1] = clip((298 * c - 100 * d - 208 * e + 128) >> 8);
            row[x * 4 + 2] = clip((298 * c + 409 * e + 128) >> 8);
            row[x * 4 + 3] = 255;
        }
    }
    return S_OK;
}

#ifdef EVANI_VCAM_DIAG
void EvcamDiag(const wchar_t* fmt, ...)
{
    wchar_t line[512];
    va_list args;
    va_start(args, fmt);
    _vsnwprintf_s(line, _countof(line), _TRUNCATE, fmt, args);
    va_end(args);
    wchar_t dir[MAX_PATH];
    if (!GetTempPathW(MAX_PATH, dir))
        return;
    std::wstring path = std::wstring(dir) + L"evani-vcam-diag.txt";
    HANDLE f = CreateFileW(path.c_str(), FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS, 0, nullptr);
    if (f == INVALID_HANDLE_VALUE)
        return;
    char utf8[1024];
    int n = WideCharToMultiByte(CP_UTF8, 0, line, -1, utf8, sizeof(utf8) - 2, nullptr, nullptr);
    if (n > 0) {
        utf8[n - 1] = '\r';
        utf8[n] = '\n';
        DWORD put = 0;
        WriteFile(f, utf8, n + 1, &put, nullptr);
    }
    CloseHandle(f);
}
#endif

} // namespace evcam
