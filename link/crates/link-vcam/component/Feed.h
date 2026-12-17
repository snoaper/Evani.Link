// Pictures from the signed-in user's own Evani.Link agent (Evani.Link's own code, not from
// VCamSample).
//
// The agent writes, on the virtual camera's own device-interface key (IMFVirtualCamera::
// AddRegistryEntry), the name of its pipe and the user's SID. This component connects only while
// an app has the camera open, checks that the pipe belongs to that user (its owner SID), and reads
// fixed-size messages it validates field by field before it copies one byte of picture. It never
// loads a file, never writes one (a release build logs nothing) and parses nothing else.
//
// Wire format (little-endian; the Rust side is link-vcam/src/wire.rs, keep them the same):
//   Header (32 bytes): magic "EVCM", version 1, kind, width, height, len, status, time_us
//   agent -> camera: Frame (kind 1): exactly 1280 x 720 NV12 (len 1 382 400) follows
//                    Status (kind 2): len 0, status < STATUS_COUNT
//   camera -> agent: Start (kind 16), Stop (kind 17): len 0
#pragma once

namespace evcam {

constexpr uint32_t kWidth = 1280;
constexpr uint32_t kHeight = 720;
constexpr uint32_t kFps = 30;
constexpr uint32_t kFrameBytes = kWidth * kHeight * 3 / 2;
constexpr uint32_t kMagic = 0x4D435645; // "EVCM"
constexpr uint16_t kVersion = 1;
constexpr ULONGLONG kStaleMs = 2000; // no new picture for this long: "no signal"

enum Kind : uint16_t { KindFrame = 1, KindStatus = 2, KindStart = 16, KindStop = 17 };

enum Status : uint32_t {
    StatusLive = 0,     // pictures follow
    StatusNoSignal = 1, // the other PC isn't sending (switched off there, not linked)
    StatusBlocked = 2,  // Windows' camera privacy setting on the other PC blocked its camera
    StatusBusy = 3,     // the other PC's camera is in use by another app there
    StatusOff = 4,      // the other PC's owner pressed Stop or switched sharing off
    StatusCount = 5,
};

#pragma pack(push, 1)
struct Header {
    uint32_t magic;
    uint16_t version;
    uint16_t kind;
    uint32_t width;
    uint32_t height;
    uint32_t len;
    uint32_t status;
    uint64_t time_us;
};
#pragma pack(pop)
static_assert(sizeof(Header) == 32, "the header is 32 bytes on both sides");

// Where the agent is: its pipe and the user it runs as.
struct Where {
    std::wstring pipe;
    std::wstring owner_sid;
};

// `\\.\pipe\EvaniLink.Camera.` and 32 lower-case hex digits; nothing else.
bool PipeNameValid(const std::wstring& name);
// `S-1-5-21-...`: digits and dashes only, of a sane length.
bool SidValid(const std::wstring& sid);
// The two values from the camera's own device-interface key; false when either is missing or
// not in its form.
bool ReadWhere(const wchar_t* symbolicLink, Where& out);
// A header the agent may send: false for anything else (the connection is then dropped).
bool HeaderValid(const Header& h);

class Feed {
public:
    Feed();
    ~Feed();
    Feed(const Feed&) = delete;
    Feed& operator=(const Feed&) = delete;

    void SetWhere(const Where& w);
    // An app opened the camera: connect to the agent and ask for pictures.
    void Start();
    // The camera was closed: say so and disconnect (the other PC's capture stops).
    void Stop();
    // One picture into a locked sample buffer: the newest from the agent, else the status picture.
    HRESULT FillNV12(BYTE* scan0, LONG pitch, DWORD length);
    HRESULT FillRGB32(BYTE* scan0, LONG pitch, DWORD length);

private:
    void Run();
    bool Session(HANDLE pipe);
    bool ServerIsOwner(HANDLE pipe);
    bool ReadExact(HANDLE pipe, void* buf, DWORD n);
    bool WriteHeader(HANDLE pipe, uint16_t kind);
    void Newest(std::vector<uint8_t>& out);

    std::mutex _lock;
    std::vector<uint8_t> _frame; // the newest picture, kFrameBytes
    bool _haveFrame = false;
    ULONGLONG _frameTick = 0;
    uint32_t _status = StatusNoSignal;
    Where _where;
    std::atomic<bool> _running{false};
    std::thread _thread;
    HANDLE _stop = nullptr; // set by Stop(): wakes every wait
    std::vector<uint8_t> _incoming;
    std::vector<uint8_t> _pic;
};

// The status picture (dark, with plain block letters) for `status`, NV12 kWidth x kHeight.
void DrawStatus(uint32_t status, std::vector<uint8_t>& nv12);

} // namespace evcam
