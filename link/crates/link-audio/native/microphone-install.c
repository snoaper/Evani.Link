// Compiled into the one-purpose Windows setup helper only. It accepts no
// path from the command line and writes only the signed embedded package.
#define WIN32_LEAN_AND_MEAN
#define UNICODE
#include <windows.h>
#include <setupapi.h>
#include <newdev.h>
#include <strsafe.h>
#include "microphone-windows.h"

static const GUID media = {0x4d36e96c,0xe325,0x11ce,{0xbf,0xc1,0x08,0x00,0x2b,0xe1,0x03,0x18}};
static const WCHAR hw[] = EL_MIC_HWID L"\0";

static BOOL stage(WCHAR *path, const WCHAR *directory, const WCHAR *filename,
                  const unsigned char *data, size_t size) {
    if (!data || !size || size > MAXDWORD ||
        FAILED(StringCchPrintfW(path, MAX_PATH, L"%s\\%s", directory, filename))) return FALSE;
    HANDLE h = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) return FALSE;
    DWORD written = 0;
    BOOL ok = WriteFile(h, data, (DWORD)size, &written, NULL);
    CloseHandle(h);
    return ok && written == size;
}

static BOOL matches(HDEVINFO set, SP_DEVINFO_DATA *item) {
    WCHAR ids[512] = {0};
    DWORD type = 0;
    return SetupDiGetDeviceRegistryPropertyW(set, item, SPDRP_HARDWAREID, &type,
        (PBYTE)ids, sizeof(ids)-sizeof(WCHAR), NULL) && type == REG_MULTI_SZ &&
        lstrcmpiW(ids, EL_MIC_HWID) == 0;
}

static int bind_driver(const WCHAR *path) {
    // Let Windows validate and stage the catalog before registering a device.
    WCHAR oem[MAX_PATH];
    if (!SetupCopyOEMInfW(path, NULL, SPOST_PATH, 0, oem, MAX_PATH, NULL, NULL)) return 1;
    HDEVINFO devices = SetupDiGetClassDevsW(&media, NULL, NULL, 0);
    if (devices == INVALID_HANDLE_VALUE) return 1;
    SP_DEVINFO_DATA item = {0};
    item.cbSize = sizeof(item);
    BOOL found = FALSE, added = FALSE;
    for (DWORD i = 0; SetupDiEnumDeviceInfo(devices, i, &item); ++i) {
        if (matches(devices, &item)) { found = TRUE; break; }
    }
    if (!found && GetLastError() == ERROR_NO_MORE_ITEMS) {
        if (SetupDiCreateDeviceInfoW(devices, L"MEDIA", &media, L"Evani.Link Microphone",
            NULL, DICD_GENERATE_ID, &item) &&
            SetupDiSetDeviceRegistryPropertyW(devices, &item, SPDRP_HARDWAREID, (const BYTE*)hw, sizeof(hw)) &&
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, devices, &item)) added = TRUE;
    }
    BOOL reboot = FALSE;
    BOOL ok = (found || added) && UpdateDriverForPlugAndPlayDevicesW(
        NULL, EL_MIC_HWID, path, 0, &reboot);
    if (!ok && added) SetupDiCallClassInstaller(DIF_REMOVE, devices, &item);
    SetupDiDestroyDeviceInfoList(devices);
    return ok ? (reboot ? 3010 : 0) : 1;
}

// A fresh subfolder of the protected Windows directory. Never give a pathname
// from a user-writable application directory to an elevated driver installer.
int evani_bind_microphone(const unsigned char *inf, size_t ninf,
                          const unsigned char *cat, size_t ncat,
                          const unsigned char *sys, size_t nsys) {
    WCHAR root[MAX_PATH], dir[MAX_PATH];
    UINT n = GetWindowsDirectoryW(root, MAX_PATH);
    if (!n || n >= MAX_PATH || FAILED(StringCchPrintfW(dir, MAX_PATH,
        L"%s\\EvaniMic-%lu-%llu", root, GetCurrentProcessId(), GetTickCount64())) ||
        !CreateDirectoryW(dir, NULL)) return 1;
    WCHAR a[MAX_PATH] = {0}, b[MAX_PATH] = {0}, c[MAX_PATH] = {0};
    int result = 1;
    if (stage(a, dir, L"EvaniLinkMicrophone.inf", inf, ninf) &&
        stage(b, dir, L"EvaniLinkMicrophone.cat", cat, ncat) &&
        stage(c, dir, L"EvaniLinkMicrophone.sys", sys, nsys)) {
        result = bind_driver(a);
    }
    if (*a) DeleteFileW(a);
    if (*b) DeleteFileW(b);
    if (*c) DeleteFileW(c);
    RemoveDirectoryW(dir);
    return result;
}
