// Adapted from VCamSample's MediaSource.cpp, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). See MediaSource.h for Evani.Link's changes.
#include "pch.h"
#include "MediaSource.h"

HRESULT MediaSource::Initialize(IMFAttributes* attributes)
{
    if (attributes)
        EVCAM_RETURN_IF_FAILED(attributes->CopyAllItems(this));

    // The camera profiles Windows asks a camera for (as the sample).
    winrt::com_ptr<IMFSensorProfileCollection> collection;
    EVCAM_RETURN_IF_FAILED(MFCreateSensorProfileCollection(collection.put()));
    winrt::com_ptr<IMFSensorProfile> profile;
    EVCAM_RETURN_IF_FAILED(MFCreateSensorProfile(KSCAMERAPROFILE_Legacy, 0, nullptr, profile.put()));
    EVCAM_RETURN_IF_FAILED(profile->AddProfileFilter(0, L"((RES==;FRT<=30,1;SUT==))"));
    EVCAM_RETURN_IF_FAILED(collection->AddProfile(profile.get()));
    EVCAM_RETURN_IF_FAILED(SetUnknown(MF_DEVICEMFT_SENSORPROFILE_COLLECTION, collection.get()));

    _stream = winrt::make_self<MediaStream>();
    EVCAM_RETURN_IF_FAILED(_stream->Initialize(this, 0));

    winrt::com_ptr<IMFStreamDescriptor> desc;
    EVCAM_RETURN_IF_FAILED(_stream->GetStreamDescriptor(desc.put()));
    IMFStreamDescriptor* list[1] = {desc.get()};
    EVCAM_RETURN_IF_FAILED(MFCreatePresentationDescriptor(1, list, _descriptor.put()));
    EVCAM_RETURN_IF_FAILED(MFCreateEventQueue(_queue.put()));
    return S_OK;
}

void MediaSource::SetWhere(const evcam::Where& where)
{
    winrt::slim_lock_guard lock(_lock);
    if (_stream)
        _stream->SetWhere(where);
}

// IMFMediaEventGenerator
STDMETHODIMP MediaSource::BeginGetEvent(IMFAsyncCallback* pCallback, IUnknown* punkState)
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->BeginGetEvent(pCallback, punkState);
}

STDMETHODIMP MediaSource::EndGetEvent(IMFAsyncResult* pResult, IMFMediaEvent** ppEvent)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppEvent);
    *ppEvent = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->EndGetEvent(pResult, ppEvent);
}

STDMETHODIMP MediaSource::GetEvent(DWORD dwFlags, IMFMediaEvent** ppEvent)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppEvent);
    *ppEvent = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->GetEvent(dwFlags, ppEvent);
}

STDMETHODIMP MediaSource::QueueEvent(MediaEventType met, REFGUID guidExtendedType, HRESULT hrStatus, const PROPVARIANT* pvValue)
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->QueueEventParamVar(met, guidExtendedType, hrStatus, pvValue);
}

// IMFMediaSource
STDMETHODIMP MediaSource::CreatePresentationDescriptor(IMFPresentationDescriptor** ppPresentationDescriptor)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppPresentationDescriptor);
    *ppPresentationDescriptor = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_descriptor);
    return _descriptor->Clone(ppPresentationDescriptor);
}

STDMETHODIMP MediaSource::GetCharacteristics(DWORD* pdwCharacteristics)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, pdwCharacteristics);
    *pdwCharacteristics = MFMEDIASOURCE_IS_LIVE;
    return S_OK;
}

STDMETHODIMP MediaSource::Pause()
{
    return MF_E_INVALID_STATE_TRANSITION;
}

STDMETHODIMP MediaSource::Shutdown()
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    _queue->Shutdown();
    _queue = nullptr;
    if (_stream)
        _stream->Shutdown();
    _descriptor = nullptr;
    _attributes = nullptr;
    return S_OK;
}

STDMETHODIMP MediaSource::Start(IMFPresentationDescriptor* pPresentationDescriptor, const GUID* pguidTimeFormat, const PROPVARIANT* pvarStartPosition)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, pPresentationDescriptor);
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, pvarStartPosition);
    EVCAM_RETURN_HR_IF(E_INVALIDARG, pguidTimeFormat && *pguidTimeFormat != GUID_NULL);
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue || !_descriptor || !_stream);

    DWORD count = 0;
    EVCAM_RETURN_IF_FAILED(pPresentationDescriptor->GetStreamDescriptorCount(&count));
    EVCAM_RETURN_HR_IF(E_INVALIDARG, count != 1);

    PROPVARIANT time;
    PropVariantInit(&time);
    EVCAM_RETURN_IF_FAILED(InitPropVariantFromInt64(MFGetSystemTime(), &time));

    winrt::com_ptr<IMFStreamDescriptor> desc;
    BOOL selected = FALSE;
    EVCAM_RETURN_IF_FAILED(pPresentationDescriptor->GetStreamDescriptorByIndex(0, &selected, desc.put()));
    DWORD id = 0;
    EVCAM_RETURN_IF_FAILED(desc->GetStreamIdentifier(&id));
    EVCAM_RETURN_HR_IF(E_INVALIDARG, id != 0);

    MF_STREAM_STATE state = MF_STREAM_STATE_STOPPED;
    EVCAM_RETURN_IF_FAILED(_stream->GetStreamState(&state));
    const BOOL running = state != MF_STREAM_STATE_STOPPED;
    if (selected && !running) {
        EVCAM_RETURN_IF_FAILED(_descriptor->SelectStream(0));
        winrt::com_ptr<IUnknown> unk;
        unk.copy_from(static_cast<IMFMediaStream2*>(_stream.get()));
        EVCAM_RETURN_IF_FAILED(_queue->QueueEventParamUnk(MENewStream, GUID_NULL, S_OK, unk.get()));
        winrt::com_ptr<IMFMediaTypeHandler> handler;
        winrt::com_ptr<IMFMediaType> type;
        EVCAM_RETURN_IF_FAILED(desc->GetMediaTypeHandler(handler.put()));
        EVCAM_RETURN_IF_FAILED(handler->GetCurrentMediaType(type.put()));
        EVCAM_RETURN_IF_FAILED(_stream->Start(type.get()));
    } else if (!selected && running) {
        EVCAM_RETURN_IF_FAILED(_descriptor->DeselectStream(0));
        EVCAM_RETURN_IF_FAILED(_stream->Stop());
    }
    const HRESULT hr = _queue->QueueEventParamVar(MESourceStarted, GUID_NULL, S_OK, &time);
    PropVariantClear(&time);
    return hr;
}

STDMETHODIMP MediaSource::Stop()
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue || !_descriptor || !_stream);
    PROPVARIANT time;
    PropVariantInit(&time);
    EVCAM_RETURN_IF_FAILED(InitPropVariantFromInt64(MFGetSystemTime(), &time));
    EVCAM_RETURN_IF_FAILED(_stream->Stop());
    EVCAM_RETURN_IF_FAILED(_descriptor->DeselectStream(0));
    const HRESULT hr = _queue->QueueEventParamVar(MESourceStopped, GUID_NULL, S_OK, &time);
    PropVariantClear(&time);
    return hr;
}

// IMFMediaSourceEx
STDMETHODIMP MediaSource::GetSourceAttributes(IMFAttributes** ppAttributes)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppAttributes);
    return QueryInterface(IID_PPV_ARGS(ppAttributes));
}

STDMETHODIMP MediaSource::GetStreamAttributes(DWORD dwStreamIdentifier, IMFAttributes** ppAttributes)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppAttributes);
    *ppAttributes = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(E_FAIL, dwStreamIdentifier != 0 || !_stream);
    return _stream->QueryInterface(IID_PPV_ARGS(ppAttributes));
}

STDMETHODIMP MediaSource::SetD3DManager(IUnknown* pManager)
{
    // CPU pictures only: the manager isn't handed on, so every app (browsers and Teams, which
    // have none) gets the same path.
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, pManager);
    return S_OK;
}

// IMFGetService
STDMETHODIMP MediaSource::GetService(REFGUID, REFIID, LPVOID* ppvObject)
{
    if (ppvObject)
        *ppvObject = nullptr;
    return MF_E_UNSUPPORTED_SERVICE;
}

// IMFSampleAllocatorControl
STDMETHODIMP MediaSource::SetDefaultAllocator(DWORD dwOutputStreamID, IUnknown* pAllocator)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, pAllocator);
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(E_FAIL, dwOutputStreamID != 0 || !_stream);
    return _stream->SetAllocator(pAllocator);
}

STDMETHODIMP MediaSource::GetAllocatorUsage(DWORD dwOutputStreamID, DWORD* pdwInputStreamID, MFSampleAllocatorUsage* peUsage)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, peUsage);
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, pdwInputStreamID);
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(E_FAIL, dwOutputStreamID != 0 || !_stream);
    *pdwInputStreamID = dwOutputStreamID;
    *peUsage = _stream->GetAllocatorUsage();
    return S_OK;
}

// IKsControl: no properties, methods or events.
STDMETHODIMP_(NTSTATUS) MediaSource::KsProperty(PKSPROPERTY property, ULONG, LPVOID, ULONG, ULONG* bytesReturned)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, property);
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, bytesReturned);
    return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
}

STDMETHODIMP_(NTSTATUS) MediaSource::KsMethod(PKSMETHOD method, ULONG, LPVOID, ULONG, ULONG* bytesReturned)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, method);
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, bytesReturned);
    return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
}

STDMETHODIMP_(NTSTATUS) MediaSource::KsEvent(PKSEVENT, ULONG, LPVOID, ULONG, ULONG* bytesReturned)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, bytesReturned);
    return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
}
