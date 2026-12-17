// Adapted from VCamSample's MediaStream.cpp, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). See MediaStream.h for Evani.Link's changes.
#include "pch.h"
#include "MediaStream.h"

namespace {

HRESULT MakeType(const GUID& subtype, UINT32 stride, UINT32 bitsPerPixelTimes2, IMFMediaType** out)
{
    winrt::com_ptr<IMFMediaType> t;
    EVCAM_RETURN_IF_FAILED(MFCreateMediaType(t.put()));
    EVCAM_RETURN_IF_FAILED(t->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
    EVCAM_RETURN_IF_FAILED(t->SetGUID(MF_MT_SUBTYPE, subtype));
    EVCAM_RETURN_IF_FAILED(MFSetAttributeSize(t.get(), MF_MT_FRAME_SIZE, evcam::kWidth, evcam::kHeight));
    EVCAM_RETURN_IF_FAILED(t->SetUINT32(MF_MT_DEFAULT_STRIDE, stride));
    EVCAM_RETURN_IF_FAILED(t->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
    EVCAM_RETURN_IF_FAILED(t->SetUINT32(MF_MT_ALL_SAMPLES_INDEPENDENT, TRUE));
    EVCAM_RETURN_IF_FAILED(MFSetAttributeRatio(t.get(), MF_MT_FRAME_RATE, evcam::kFps, 1));
    EVCAM_RETURN_IF_FAILED(MFSetAttributeRatio(t.get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1));
    const UINT32 bitrate = evcam::kWidth * evcam::kHeight * bitsPerPixelTimes2 / 2 * evcam::kFps;
    EVCAM_RETURN_IF_FAILED(t->SetUINT32(MF_MT_AVG_BITRATE, bitrate));
    *out = t.detach();
    return S_OK;
}

} // namespace

HRESULT MediaStream::Initialize(IMFMediaSource* source, int index)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, source);
    _source.copy_from(source);
    _index = index;

    EVCAM_RETURN_IF_FAILED(SetGUID(MF_DEVICESTREAM_STREAM_CATEGORY, PINNAME_VIDEO_CAPTURE));
    EVCAM_RETURN_IF_FAILED(SetUINT32(MF_DEVICESTREAM_STREAM_ID, index));
    EVCAM_RETURN_IF_FAILED(SetUINT32(MF_DEVICESTREAM_FRAMESERVER_SHARED, 1));
    EVCAM_RETURN_IF_FAILED(SetUINT32(MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes::MFFrameSourceTypes_Color));
    EVCAM_RETURN_IF_FAILED(MFCreateEventQueue(_queue.put()));

    // NV12 first (what call apps and browsers take best), RGB32 for the rest.
    IMFMediaType* types[2] = {};
    EVCAM_RETURN_IF_FAILED(MakeType(MFVideoFormat_NV12, evcam::kWidth, 24, &types[0]));
    HRESULT hr = MakeType(MFVideoFormat_RGB32, evcam::kWidth * 4, 64, &types[1]);
    if (SUCCEEDED(hr))
        hr = MFCreateStreamDescriptor(_index, 2, types, _descriptor.put());
    winrt::com_ptr<IMFMediaTypeHandler> handler;
    if (SUCCEEDED(hr))
        hr = _descriptor->GetMediaTypeHandler(handler.put());
    if (SUCCEEDED(hr))
        hr = handler->SetCurrentMediaType(types[0]);
    for (auto* t : types)
        if (t)
            t->Release();
    return hr;
}

HRESULT MediaStream::Start(IMFMediaType* type)
{
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue || !_allocator);
    if (type) {
        GUID sub = GUID_NULL;
        EVCAM_RETURN_IF_FAILED(type->GetGUID(MF_MT_SUBTYPE, &sub));
        EVCAM_RETURN_HR_IF(MF_E_INVALIDMEDIATYPE, sub != MFVideoFormat_NV12 && sub != MFVideoFormat_RGB32);
        _format = sub;
    }
    winrt::com_ptr<IMFMediaTypeHandler> handler;
    winrt::com_ptr<IMFMediaType> current;
    EVCAM_RETURN_IF_FAILED(_descriptor->GetMediaTypeHandler(handler.put()));
    EVCAM_RETURN_IF_FAILED(handler->GetCurrentMediaType(current.put()));
    EVCAM_RETURN_IF_FAILED(_allocator->InitializeSampleAllocator(10, type ? type : current.get()));
    // Only now, while an app has the camera open, does the agent hear from us.
    _feed.Start();
    EVCAM_RETURN_IF_FAILED(_queue->QueueEventParamVar(MEStreamStarted, GUID_NULL, S_OK, nullptr));
    _state = MF_STREAM_STATE_RUNNING;
    return S_OK;
}

HRESULT MediaStream::Stop()
{
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue || !_allocator);
    _feed.Stop();
    EVCAM_RETURN_IF_FAILED(_allocator->UninitializeSampleAllocator());
    EVCAM_RETURN_IF_FAILED(_queue->QueueEventParamVar(MEStreamStopped, GUID_NULL, S_OK, nullptr));
    _state = MF_STREAM_STATE_STOPPED;
    return S_OK;
}

HRESULT MediaStream::SetAllocator(IUnknown* allocator)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, allocator);
    _allocator = nullptr;
    return allocator->QueryInterface(IID_PPV_ARGS(_allocator.put()));
}

void MediaStream::Shutdown()
{
    _feed.Stop();
    if (_queue) {
        _queue->Shutdown();
        _queue = nullptr;
    }
    _descriptor = nullptr;
    _source = nullptr;
    _attributes = nullptr;
}

// IMFMediaEventGenerator
STDMETHODIMP MediaStream::BeginGetEvent(IMFAsyncCallback* pCallback, IUnknown* punkState)
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->BeginGetEvent(pCallback, punkState);
}

STDMETHODIMP MediaStream::EndGetEvent(IMFAsyncResult* pResult, IMFMediaEvent** ppEvent)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppEvent);
    *ppEvent = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->EndGetEvent(pResult, ppEvent);
}

STDMETHODIMP MediaStream::GetEvent(DWORD dwFlags, IMFMediaEvent** ppEvent)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppEvent);
    *ppEvent = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->GetEvent(dwFlags, ppEvent);
}

STDMETHODIMP MediaStream::QueueEvent(MediaEventType met, REFGUID guidExtendedType, HRESULT hrStatus, const PROPVARIANT* pvValue)
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_queue);
    return _queue->QueueEventParamVar(met, guidExtendedType, hrStatus, pvValue);
}

// IMFMediaStream
STDMETHODIMP MediaStream::GetMediaSource(IMFMediaSource** ppMediaSource)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppMediaSource);
    *ppMediaSource = nullptr;
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_source);
    _source.copy_to(ppMediaSource);
    return S_OK;
}

STDMETHODIMP MediaStream::GetStreamDescriptor(IMFStreamDescriptor** ppStreamDescriptor)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, ppStreamDescriptor);
    *ppStreamDescriptor = nullptr;
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_descriptor);
    _descriptor.copy_to(ppStreamDescriptor);
    return S_OK;
}

STDMETHODIMP MediaStream::RequestSample(IUnknown* pToken)
{
    winrt::slim_lock_guard lock(_lock);
    EVCAM_RETURN_HR_IF(MF_E_SHUTDOWN, !_allocator || !_queue);

    winrt::com_ptr<IMFSample> sample;
    EVCAM_RETURN_IF_FAILED(_allocator->AllocateSample(sample.put()));
    EVCAM_RETURN_IF_FAILED(sample->SetSampleTime(MFGetSystemTime()));
    EVCAM_RETURN_IF_FAILED(sample->SetSampleDuration(10'000'000 / evcam::kFps));

    winrt::com_ptr<IMFMediaBuffer> buffer;
    winrt::com_ptr<IMF2DBuffer2> buffer2d;
    EVCAM_RETURN_IF_FAILED(sample->GetBufferByIndex(0, buffer.put()));
    EVCAM_RETURN_IF_FAILED(buffer->QueryInterface(IID_PPV_ARGS(buffer2d.put())));
    BYTE* scan0 = nullptr;
    BYTE* start = nullptr;
    LONG pitch = 0;
    DWORD length = 0;
    EVCAM_RETURN_IF_FAILED(buffer2d->Lock2DSize(MF2DBuffer_LockFlags_Write, &scan0, &pitch, &start, &length));
    // The length counts from the buffer's start; the picture from its first row.
    const DWORD usable = pitch < 0 ? length : static_cast<DWORD>(length - (scan0 - start));
    const HRESULT filled = _format == MFVideoFormat_RGB32 ? _feed.FillRGB32(scan0, pitch, usable) : _feed.FillNV12(scan0, pitch, usable);
    buffer2d->Unlock2D();
    EVCAM_RETURN_IF_FAILED(filled);

    if (pToken)
        EVCAM_RETURN_IF_FAILED(sample->SetUnknown(MFSampleExtension_Token, pToken));
    return _queue->QueueEventParamUnk(MEMediaSample, GUID_NULL, S_OK, sample.get());
}

// IMFMediaStream2
STDMETHODIMP MediaStream::SetStreamState(MF_STREAM_STATE value)
{
    if (_state == value)
        return S_OK;
    switch (value) {
    case MF_STREAM_STATE_PAUSED:
        EVCAM_RETURN_HR_IF(MF_E_INVALID_STATE_TRANSITION, _state != MF_STREAM_STATE_RUNNING);
        _state = value;
        return S_OK;
    case MF_STREAM_STATE_RUNNING:
        return Start(nullptr);
    case MF_STREAM_STATE_STOPPED:
        return Stop();
    default:
        return MF_E_INVALID_STATE_TRANSITION;
    }
}

STDMETHODIMP MediaStream::GetStreamState(MF_STREAM_STATE* value)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, value);
    *value = _state;
    return S_OK;
}

// IKsControl: no properties, methods or events.
STDMETHODIMP_(NTSTATUS) MediaStream::KsProperty(PKSPROPERTY property, ULONG, LPVOID, ULONG, ULONG* bytesReturned)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, property);
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, bytesReturned);
    return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
}

STDMETHODIMP_(NTSTATUS) MediaStream::KsMethod(PKSMETHOD method, ULONG, LPVOID, ULONG, ULONG* bytesReturned)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, method);
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, bytesReturned);
    return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
}

STDMETHODIMP_(NTSTATUS) MediaStream::KsEvent(PKSEVENT, ULONG, LPVOID, ULONG, ULONG* bytesReturned)
{
    EVCAM_RETURN_HR_IF_NULL(E_POINTER, bytesReturned);
    return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
}
