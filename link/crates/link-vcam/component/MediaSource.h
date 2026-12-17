// The camera's media source: what Windows' Frame Server loads for "<PC name> camera".
//
// Adapted from VCamSample's MediaSource, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). Evani.Link's changes: one stream fed by the agent's pipe (it is told
// where by the activator); no AppX lookup; no WIL, no tracing.
#pragma once

#include "MediaStream.h"

struct MediaSource : winrt::implements<MediaSource, CBaseAttributes<IMFAttributes>, IMFMediaSourceEx, IMFGetService, IKsControl, IMFSampleAllocatorControl>
{
public:
    // IMFMediaEventGenerator
    STDMETHOD(BeginGetEvent)(IMFAsyncCallback* pCallback, IUnknown* punkState);
    STDMETHOD(EndGetEvent)(IMFAsyncResult* pResult, IMFMediaEvent** ppEvent);
    STDMETHOD(GetEvent)(DWORD dwFlags, IMFMediaEvent** ppEvent);
    STDMETHOD(QueueEvent)(MediaEventType met, REFGUID guidExtendedType, HRESULT hrStatus, const PROPVARIANT* pvValue);

    // IMFMediaSource
    STDMETHOD(CreatePresentationDescriptor)(IMFPresentationDescriptor** ppPresentationDescriptor);
    STDMETHOD(GetCharacteristics)(DWORD* pdwCharacteristics);
    STDMETHOD(Pause)();
    STDMETHOD(Shutdown)();
    STDMETHOD(Start)(IMFPresentationDescriptor* pPresentationDescriptor, const GUID* pguidTimeFormat, const PROPVARIANT* pvarStartPosition);
    STDMETHOD(Stop)();

    // IMFMediaSourceEx
    STDMETHOD(GetSourceAttributes)(IMFAttributes** ppAttributes);
    STDMETHOD(GetStreamAttributes)(DWORD dwStreamIdentifier, IMFAttributes** ppAttributes);
    STDMETHOD(SetD3DManager)(IUnknown* pManager);

    // IMFGetService
    STDMETHOD(GetService)(REFGUID guidService, REFIID riid, LPVOID* ppvObject);

    // IMFSampleAllocatorControl
    STDMETHOD(SetDefaultAllocator)(DWORD dwOutputStreamID, IUnknown* pAllocator);
    STDMETHOD(GetAllocatorUsage)(DWORD dwOutputStreamID, DWORD* pdwInputStreamID, MFSampleAllocatorUsage* peUsage);

    // IKsControl
    STDMETHOD_(NTSTATUS, KsProperty)(PKSPROPERTY Property, ULONG PropertyLength, LPVOID PropertyData, ULONG DataLength, ULONG* BytesReturned);
    STDMETHOD_(NTSTATUS, KsMethod)(PKSMETHOD Method, ULONG MethodLength, LPVOID MethodData, ULONG DataLength, ULONG* BytesReturned);
    STDMETHOD_(NTSTATUS, KsEvent)(PKSEVENT Event, ULONG EventLength, LPVOID EventData, ULONG DataLength, ULONG* BytesReturned);

public:
    HRESULT Initialize(IMFAttributes* attributes);
    void SetWhere(const evcam::Where& where);

private:
    winrt::slim_mutex _lock;
    winrt::com_ptr<MediaStream> _stream;
    winrt::com_ptr<IMFMediaEventQueue> _queue;
    winrt::com_ptr<IMFPresentationDescriptor> _descriptor;
};
