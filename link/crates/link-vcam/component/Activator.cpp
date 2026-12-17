// The object Frame Server creates first; it makes the media source.
//
// Adapted from VCamSample's Activator, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). Evani.Link's changes: at activation it reads where the agent's pipe is
// from this camera's own device-interface key (by the camera's symbolic link, which Frame Server
// gives in the attributes) and hands it to the source; no client-process lookup; no WIL.
#include "pch.h"
#include "MediaSource.h"
#include "Activator.h"

HRESULT Activator::Initialize()
{
    _source = winrt::make_self<MediaSource>();
    EVCAM_RETURN_IF_FAILED(SetUINT32(MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES, 1));
    EVCAM_RETURN_IF_FAILED(SetGUID(MFT_TRANSFORM_CLSID_Attribute, CLSID_EvaniLinkCamera));
    return _source->Initialize(this);
}

STDMETHODIMP Activator::ActivateObject(REFIID riid, void** ppv)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppv);
    *ppv = nullptr;
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_source);

    LPWSTR link = nullptr;
    UINT32 cch = 0;
    if (SUCCEEDED(GetAllocatedString(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, &link, &cch)) && link) {
        evcam::Where where;
        if (evcam::ReadWhere(link, where)) {
            _source->SetWhere(where);
        } else {
            EVCAM_DIAG(L"the camera's key has no valid agent pipe: %s", link);
        }
        CoTaskMemFree(link);
    } else {
        EVCAM_DIAG(L"no symbolic link in the activation attributes");
#ifdef EVANI_VCAM_DIAG
        UINT32 n = 0;
        if (SUCCEEDED(GetCount(&n))) {
            for (UINT32 i = 0; i < n; i++) {
                GUID key = {};
                if (SUCCEEDED(GetItemByIndex(i, &key, nullptr))) {
                    wchar_t text[64] = {};
                    StringFromGUID2(key, text, 64);
                    EVCAM_DIAG(L"attribute %s", text);
                }
            }
        }
#endif
    }
    return _source->QueryInterface(riid, ppv);
}

STDMETHODIMP Activator::ShutdownObject()
{
    return S_OK;
}

STDMETHODIMP Activator::DetachObject()
{
    _source = nullptr;
    return S_OK;
}
