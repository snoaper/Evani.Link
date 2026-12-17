// The camera's one video stream.
//
// Adapted from VCamSample's MediaStream, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). Evani.Link's changes: pictures come from Feed (the agent's pipe), not
// a generator; NV12 first then RGB32, 1280 x 720 at 30; CPU pictures only (no Direct3D manager is
// handed to the allocator, so browsers and Teams get the same path); the stream-state comparison
// is fixed (`==`, the sample had `=`); no WIL, no tracing.
#pragma once

#include "Attributes.h"
#include "Feed.h"

struct MediaStream : winrt::implements<MediaStream, CBaseAttributes<IMFAttributes>, IMFMediaStream2, IKsControl>
{
public:
    // IMFMediaEventGenerator
    STDMETHOD(BeginGetEvent)(IMFAsyncCallback* pCallback, IUnknown* punkState);
    STDMETHOD(EndGetEvent)(IMFAsyncResult* pResult, IMFMediaEvent** ppEvent);
    STDMETHOD(GetEvent)(DWORD dwFlags, IMFMediaEvent** ppEvent);
    STDMETHOD(QueueEvent)(MediaEventType met, REFGUID guidExtendedType, HRESULT hrStatus, const PROPVARIANT* pvValue);

    // IMFMediaStream
    STDMETHOD(GetMediaSource)(IMFMediaSource** ppMediaSource);
    STDMETHOD(GetStreamDescriptor)(IMFStreamDescriptor** ppStreamDescriptor);
    STDMETHOD(RequestSample)(IUnknown* pToken);

    // IMFMediaStream2
    STDMETHOD(SetStreamState)(MF_STREAM_STATE value);
    STDMETHOD(GetStreamState)(MF_STREAM_STATE* value);

    // IKsControl
    STDMETHOD_(NTSTATUS, KsProperty)(PKSPROPERTY Property, ULONG PropertyLength, LPVOID PropertyData, ULONG DataLength, ULONG* BytesReturned);
    STDMETHOD_(NTSTATUS, KsMethod)(PKSMETHOD Method, ULONG MethodLength, LPVOID MethodData, ULONG DataLength, ULONG* BytesReturned);
    STDMETHOD_(NTSTATUS, KsEvent)(PKSEVENT Event, ULONG EventLength, LPVOID EventData, ULONG DataLength, ULONG* BytesReturned);

public:
    HRESULT Initialize(IMFMediaSource* source, int index);
    void SetWhere(const evcam::Where& where) { _feed.SetWhere(where); }
    HRESULT SetAllocator(IUnknown* allocator);
    MFSampleAllocatorUsage GetAllocatorUsage() { return MFSampleAllocatorUsage_UsesProvidedAllocator; }
    HRESULT Start(IMFMediaType* type);
    HRESULT Stop();
    void Shutdown();

private:
    winrt::slim_mutex _lock;
    MF_STREAM_STATE _state = MF_STREAM_STATE_STOPPED;
    GUID _format = MFVideoFormat_NV12;
    evcam::Feed _feed;
    winrt::com_ptr<IMFStreamDescriptor> _descriptor;
    winrt::com_ptr<IMFMediaEventQueue> _queue;
    winrt::com_ptr<IMFMediaSource> _source;
    winrt::com_ptr<IMFVideoSampleAllocatorEx> _allocator;
    int _index = 0;
};
