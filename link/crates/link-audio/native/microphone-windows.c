// User-mode client for the Evani.Link Microphone capture filter. The
// audio service handles app access to the input. This client only injects.
#ifndef UNICODE
#define UNICODE
#endif
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <setupapi.h>
#include <ks.h>
#include <ksmedia.h>
#include <stdint.h>
#include "microphone.h"
#include "microphone-windows.h"

static const GUID captureCategory = EL_GUID(STATIC_KSCATEGORY_AUDIO);
static const GUID micProperties = EL_MIC_PROPERTY_SET;

int32_t evani_mic_running(uintptr_t id) {
    KSPROPERTY prop = {0};
    prop.Set = micProperties;
    prop.Id = EL_QUERY_ID;
    prop.Flags = KSPROPERTY_TYPE_GET;
    DWORD response = 0, bytes = 0;
    if (!DeviceIoControl((HANDLE)id, IOCTL_KS_PROPERTY, &prop, sizeof(prop),
                         &response, sizeof(response), &bytes, NULL) || bytes != sizeof(response)) return -1;
    return response == EL_QUERY_RUNNING ? 1 : response == EL_QUERY_READY ? 0 : -1;
}

uintptr_t evani_mic_device(void) {
    HDEVINFO devices = SetupDiGetClassDevsW(&captureCategory, NULL, NULL,
                                            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
    if (devices == INVALID_HANDLE_VALUE) return 0;
    uintptr_t result = 0;
    SP_DEVICE_INTERFACE_DATA iface = {0};
    iface.cbSize = sizeof(iface);
    for (DWORD i = 0; SetupDiEnumDeviceInterfaces(devices, NULL, &captureCategory, i, &iface); ++i) {
        SP_DEVINFO_DATA info = {0};
        info.cbSize = sizeof(info);
        DWORD required = 0;
        SetupDiGetDeviceInterfaceDetailW(devices, &iface, NULL, 0, &required, NULL);
        if (required < sizeof(SP_DEVICE_INTERFACE_DETAIL_DATA_W) || required > 65536) continue;
        PSP_DEVICE_INTERFACE_DETAIL_DATA_W path =
            (PSP_DEVICE_INTERFACE_DETAIL_DATA_W)HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, required);
        if (!path) break;
        path->cbSize = sizeof(*path);
        WCHAR service[128] = {0};
        DWORD type = 0;
        if (SetupDiGetDeviceInterfaceDetailW(devices, &iface, path, required, NULL, &info) &&
            SetupDiGetDeviceRegistryPropertyW(devices, &info, SPDRP_SERVICE, &type,
                (PBYTE)service, sizeof(service)-sizeof(WCHAR), NULL) &&
            type == REG_SZ && lstrcmpiW(service, EL_MIC_SERVICE) == 0) {
            HANDLE h = CreateFileW(path->DevicePath, GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
            if (h != INVALID_HANDLE_VALUE) {
                if (evani_mic_running((uintptr_t)h) >= 0) result = (uintptr_t)h;
                else CloseHandle(h);
            }
        }
        HeapFree(GetProcessHeap(), 0, path);
        if (result) break;
    }
    SetupDiDestroyDeviceInfoList(devices);
    return result;
}

int32_t evani_mic_push(uintptr_t id, const uint8_t *pcm, uint32_t flags) {
    EvaniMicFrame frame = {0};
    frame.version = EL_MIC_VERSION;
    frame.flags = flags;
    if (pcm) CopyMemory(frame.pcm, pcm, sizeof(frame.pcm));
    KSPROPERTY prop = {0};
    prop.Set = micProperties;
    prop.Id = EL_AUDIO_ID;
    prop.Flags = KSPROPERTY_TYPE_SET;
    DWORD bytes = 0;
    BOOL ok = DeviceIoControl((HANDLE)id, IOCTL_KS_PROPERTY, &prop, sizeof(prop),
                              &frame, sizeof(frame), &bytes, NULL);
    SecureZeroMemory(&frame, sizeof(frame));
    return ok ? 0 : -1;
}
void evani_mic_close(uintptr_t id) { if (id) CloseHandle((HANDLE)id); }
