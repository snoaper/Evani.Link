// The component's entry points.
//
// Adapted from VCamSample's dllmain.cpp, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). Evani.Link's changes: its own camera id; it hands out its class only
// when it runs from under Program Files (an administrator-owned folder: the 2026 Cross Device
// Frame Server bug came from a user-writable path); no DllRegisterServer (Evani.Link's own setup
// helper writes the registration, so none of this file's code ever runs as an administrator);
// no WIL, no tracing.
#include "pch.h"
#include "MediaSource.h"
#include "Activator.h"

// {c3f7f766-d49f-4be1-991b-cbb9c98238d4}
const GUID CLSID_EvaniLinkCamera = {0xc3f7f766, 0xd49f, 0x4be1, {0x99, 0x1b, 0xcb, 0xb9, 0xc9, 0x82, 0x38, 0xd4}};

namespace {

HMODULE g_module = nullptr;

// This file's own folder is under the Program Files folder.
bool RunsFromProgramFiles()
{
    wchar_t self[MAX_PATH * 2] = {};
    const DWORD n = GetModuleFileNameW(g_module, self, static_cast<DWORD>(std::size(self)));
    if (n == 0 || n >= std::size(self))
        return false;
    PWSTR pf = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, nullptr, &pf)) || !pf)
        return false;
    std::wstring root(pf);
    CoTaskMemFree(pf);
    if (root.empty())
        return false;
    if (root.back() != L'\\')
        root.push_back(L'\\');
    std::wstring path(self, n);
    // Plain paths only: no "\\?\", no "..", no alternate streams.
    if (path.find(L"..") != std::wstring::npos || path.find(L':', 2) != std::wstring::npos)
        return false;
    return path.size() > root.size() && _wcsnicmp(path.c_str(), root.c_str(), root.size()) == 0;
}

struct ClassFactory : winrt::implements<ClassFactory, IClassFactory>
{
    STDMETHODIMP CreateInstance(IUnknown* outer, GUID const& riid, void** result) noexcept final
    {
        EVCAM_RETURN_HR_IF_NULL(E_POINTER, result);
        *result = nullptr;
        EVCAM_RETURN_HR_IF(CLASS_E_NOAGGREGATION, outer != nullptr);
        try {
            auto activator = winrt::make_self<Activator>();
            EVCAM_RETURN_IF_FAILED(activator->Initialize());
            return activator->QueryInterface(riid, result);
        } catch (...) {
            return winrt::to_hresult();
        }
    }

    STDMETHODIMP LockServer(BOOL) noexcept final
    {
        return S_OK;
    }
};

} // namespace

BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID)
{
    if (reason == DLL_PROCESS_ATTACH) {
        g_module = module;
        DisableThreadLibraryCalls(module);
    }
    return TRUE;
}

STDAPI DllCanUnloadNow()
{
    if (winrt::get_module_lock())
        return S_FALSE;
    winrt::clear_factory_cache();
    return S_OK;
}

_Check_return_ STDAPI DllGetClassObject(_In_ REFCLSID rclsid, _In_ REFIID riid, _Outptr_ LPVOID FAR* ppv)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppv);
    *ppv = nullptr;
    if (rclsid != CLSID_EvaniLinkCamera)
        return CLASS_E_CLASSNOTAVAILABLE;
    if (!RunsFromProgramFiles()) {
        EVCAM_DIAG(L"refused: not under Program Files");
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    try {
        return winrt::make_self<ClassFactory>()->QueryInterface(riid, ppv);
    } catch (...) {
        return winrt::to_hresult();
    }
}
