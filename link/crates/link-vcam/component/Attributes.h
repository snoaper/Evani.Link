// An IMFAttributes store behind any interface that derives from it.
//
// Adapted from VCamSample's CBaseAttributes (MFTools.h), Copyright (c) 2024-2026 Simon Mourier,
// MIT licence (LICENSE in this folder). Evani.Link's changes: no tracing, no WIL.
#pragma once

template <class IFACE = IMFAttributes>
struct CBaseAttributes : public IFACE
{
protected:
    winrt::com_ptr<IMFAttributes> _attributes;

    CBaseAttributes()
    {
        winrt::check_hresult(MFCreateAttributes(_attributes.put(), 0));
    }

public:
    STDMETHODIMP GetItem(REFGUID key, PROPVARIANT* value) { return _attributes ? _attributes->GetItem(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetItemType(REFGUID key, MF_ATTRIBUTE_TYPE* type) { return _attributes ? _attributes->GetItemType(key, type) : MF_E_SHUTDOWN; }
    STDMETHODIMP CompareItem(REFGUID key, REFPROPVARIANT value, BOOL* result) { return _attributes ? _attributes->CompareItem(key, value, result) : MF_E_SHUTDOWN; }
    STDMETHODIMP Compare(IMFAttributes* theirs, MF_ATTRIBUTES_MATCH_TYPE type, BOOL* result) { return _attributes ? _attributes->Compare(theirs, type, result) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetUINT32(REFGUID key, UINT32* value) { return _attributes ? _attributes->GetUINT32(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetUINT64(REFGUID key, UINT64* value) { return _attributes ? _attributes->GetUINT64(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetDouble(REFGUID key, double* value) { return _attributes ? _attributes->GetDouble(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetGUID(REFGUID key, GUID* value) { return _attributes ? _attributes->GetGUID(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetStringLength(REFGUID key, UINT32* length) { return _attributes ? _attributes->GetStringLength(key, length) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetString(REFGUID key, LPWSTR value, UINT32 size, UINT32* length) { return _attributes ? _attributes->GetString(key, value, size, length) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetAllocatedString(REFGUID key, LPWSTR* value, UINT32* length) { return _attributes ? _attributes->GetAllocatedString(key, value, length) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetBlobSize(REFGUID key, UINT32* size) { return _attributes ? _attributes->GetBlobSize(key, size) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetBlob(REFGUID key, UINT8* buf, UINT32 size, UINT32* got) { return _attributes ? _attributes->GetBlob(key, buf, size, got) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetAllocatedBlob(REFGUID key, UINT8** buf, UINT32* size) { return _attributes ? _attributes->GetAllocatedBlob(key, buf, size) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetUnknown(REFGUID key, REFIID riid, LPVOID* ppv) { return _attributes ? _attributes->GetUnknown(key, riid, ppv) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetItem(REFGUID key, REFPROPVARIANT value) { return _attributes ? _attributes->SetItem(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP DeleteItem(REFGUID key) { return _attributes ? _attributes->DeleteItem(key) : MF_E_SHUTDOWN; }
    STDMETHODIMP DeleteAllItems() { return _attributes ? _attributes->DeleteAllItems() : MF_E_SHUTDOWN; }
    STDMETHODIMP SetUINT32(REFGUID key, UINT32 value) { return _attributes ? _attributes->SetUINT32(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetUINT64(REFGUID key, UINT64 value) { return _attributes ? _attributes->SetUINT64(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetDouble(REFGUID key, double value) { return _attributes ? _attributes->SetDouble(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetGUID(REFGUID key, REFGUID value) { return _attributes ? _attributes->SetGUID(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetString(REFGUID key, LPCWSTR value) { return _attributes ? _attributes->SetString(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetBlob(REFGUID key, const UINT8* buf, UINT32 size) { return _attributes ? _attributes->SetBlob(key, buf, size) : MF_E_SHUTDOWN; }
    STDMETHODIMP SetUnknown(REFGUID key, IUnknown* value) { return _attributes ? _attributes->SetUnknown(key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP LockStore() { return _attributes ? _attributes->LockStore() : MF_E_SHUTDOWN; }
    STDMETHODIMP UnlockStore() { return _attributes ? _attributes->UnlockStore() : MF_E_SHUTDOWN; }
    STDMETHODIMP GetCount(UINT32* count) { return _attributes ? _attributes->GetCount(count) : MF_E_SHUTDOWN; }
    STDMETHODIMP GetItemByIndex(UINT32 index, GUID* key, PROPVARIANT* value) { return _attributes ? _attributes->GetItemByIndex(index, key, value) : MF_E_SHUTDOWN; }
    STDMETHODIMP CopyAllItems(IMFAttributes* dest) { return _attributes ? _attributes->CopyAllItems(dest) : MF_E_SHUTDOWN; }
};
