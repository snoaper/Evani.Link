// Evani.Link Microphone, Windows 11 x64. One root-enumerated capture
// circuit. The shared-mode Windows audio engine fans out to call apps.
// No custom device-control codes, direct pointers, playback pins or file IO.
#include <wdm.h>
#include <windef.h>
#include <mmsystem.h>
#include <ks.h>
#include <ksmedia.h>
#include <ntddk.h>
#include <wdf.h>
#include <acx.h>
#include "microphone-windows.h"
#include "queue.h"

#define EL_TAG 'iMvE'
#define EL_MAX_PACKETS 2u
#define EL_MAX_PACKET_BYTES (2u * EL_MIC_SAMPLES * 4u)
#define EL_HNS_PER_SEC 10000000ull
#define CHECK(expr) do { NTSTATUS status_ = (expr); if (!NT_SUCCESS(status_)) return status_; } while (0)
C_ASSERT(sizeof(EvaniMicFrame) == 1928);

typedef struct {
    ACXCIRCUIT circuit;
    WDFSPINLOCK guard;
    EvaniQueue audio;
    ACXSTREAM active;
} Mic;
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Mic, GetMic)

typedef struct {
    Mic *mic;
    WDFTIMER timer;
    PACX_RTPACKET packets;
    ULONG packetCount, packetBytes;
    ULONGLONG completed, lastStart, lastEnd;
    ULONGLONG origin, frequency, startFrames;
} Recording;
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Recording, GetRecording)

static const GUID audioCategory = EL_GUID(STATIC_KSCATEGORY_AUDIO);
static const GUID microphonePin = EL_GUID(STATIC_KSNODETYPE_MICROPHONE);
static const GUID audioMedia = EL_GUID(STATIC_KSDATAFORMAT_TYPE_AUDIO);
static const GUID pcmMedia = EL_GUID(STATIC_KSDATAFORMAT_SUBTYPE_PCM);
static const GUID waveMedia = EL_GUID(STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX);
static const GUID micProperties = EL_MIC_PROPERTY_SET;
static const GUID componentId = {0x8bef72b3,0xfa7a,0x4654,{0xb5,0xd3,0xc0,0xcc,0xe0,0x21,0xba,0x20}};

DRIVER_INITIALIZE DriverEntry;
static EVT_WDF_DRIVER_DEVICE_ADD Add;
static EVT_WDF_DEVICE_PREPARE_HARDWARE Prepare;
static EVT_WDF_DEVICE_RELEASE_HARDWARE Release;
static EVT_ACX_OBJECT_PROCESS_REQUEST Property;
static EVT_ACX_CIRCUIT_CREATE_STREAM NewStream;
static EVT_ACX_STREAM_ALLOCATE_RTPACKETS Allocate;
static EVT_ACX_STREAM_FREE_RTPACKETS Free;
static EVT_ACX_STREAM_PREPARE_HARDWARE Reset;
static EVT_ACX_STREAM_RELEASE_HARDWARE ReleaseStream;
static EVT_ACX_STREAM_RUN Run;
static EVT_ACX_STREAM_PAUSE Pause;
static EVT_ACX_STREAM_GET_HW_LATENCY Latency;
static EVT_ACX_STREAM_GET_CURRENT_PACKET Index;
static EVT_ACX_STREAM_GET_CAPTURE_PACKET Latest;
static EVT_ACX_STREAM_GET_PRESENTATION_POSITION Position;
static EVT_WDF_TIMER Tick;

static ACX_PROPERTY_ITEM controls[] = {
    { &micProperties, EL_QUERY_ID, ACX_PROPERTY_ITEM_FLAG_GET, Property, NULL, 0, sizeof(ULONG), 0 },
    { &micProperties, EL_AUDIO_ID, ACX_PROPERTY_ITEM_FLAG_SET, Property, NULL, 0, sizeof(EvaniMicFrame), 0 }
};

// ACX validates and marshals the property buffers before handing off here.
// A query never returns sample data. A second producer cannot replace audio
// until the previous producer stops or its short lease expires.
static VOID Property(ACXOBJECT object, WDFREQUEST request) {
    Mic *mic = GetMic(AcxCircuitGetWdfDevice((ACXCIRCUIT)object));
    ACX_REQUEST_PARAMETERS params;
    ACX_REQUEST_PARAMETERS_INIT(&params);
    AcxRequestGetParameters(request, &params);
    NTSTATUS result = STATUS_INVALID_PARAMETER;
    ULONG_PTR returned = 0;
    if (params.Type == AcxRequestTypeProperty &&
        IsEqualGUID(&params.Parameters.Property.Set, &micProperties) &&
        params.Parameters.Property.Value) {
        PVOID data = params.Parameters.Property.Value;
        ULONG bytes = params.Parameters.Property.ValueCb;
        if (params.Parameters.Property.Id == EL_QUERY_ID &&
            params.Parameters.Property.Verb == AcxPropertyVerbGet && bytes == sizeof(ULONG)) {
            WdfSpinLockAcquire(mic->guard);
            ULONG state = mic->active ? EL_QUERY_RUNNING : EL_QUERY_READY;
            WdfSpinLockRelease(mic->guard);
            RtlCopyMemory(data, &state, sizeof(state));
            returned = sizeof(state);
            result = STATUS_SUCCESS;
        } else if (params.Parameters.Property.Id == EL_AUDIO_ID &&
                   params.Parameters.Property.Verb == AcxPropertyVerbSet && bytes == sizeof(EvaniMicFrame)) {
            EvaniMicFrame frame;
            RtlCopyMemory(&frame, data, sizeof(frame));
            ULONG pid = WdfRequestGetRequestorProcessId(request);
            WdfSpinLockAcquire(mic->guard);
            if (!mic->active) result = STATUS_DEVICE_NOT_READY;
            else if (el_write(&mic->audio, &frame, pid, KeQueryInterruptTime())) result = STATUS_SUCCESS;
            WdfSpinLockRelease(mic->guard);
            RtlSecureZeroMemory(&frame, sizeof(frame));
        }
    }
    WdfRequestCompleteWithInformation(request, result, returned);
}

static VOID StopTimer(ACXSTREAM stream) {
    Recording *r = GetRecording(stream);
    Mic *m = r->mic;
    WdfSpinLockAcquire(m->guard);
    if (m->active == stream) {
        m->active = NULL;
        el_clear(&m->audio);
    }
    WdfSpinLockRelease(m->guard);
    WdfTimerStop(r->timer, TRUE);
}

static VOID DeleteBuffers(Recording *r) {
    if (!r->packets) return;
    for (ULONG i = 0; i < r->packetCount; ++i) {
        PMDL mdl = r->packets[i].RtPacketBuffer.u.MdlType.Mdl;
        if (mdl) {
            PVOID data = MmGetMdlVirtualAddress(mdl);
            ULONG size = MmGetMdlByteCount(mdl);
            IoFreeMdl(mdl);
            RtlSecureZeroMemory(data, size);
            ExFreePoolWithTag(data, EL_TAG);
        }
    }
    ExFreePoolWithTag(r->packets, EL_TAG);
    r->packets = NULL;
    r->packetCount = r->packetBytes = 0;
}

static VOID Free(ACXSTREAM stream, PACX_RTPACKET packets, ULONG count) {
    UNREFERENCED_PARAMETER(count);
    Recording *r = GetRecording(stream);
    StopTimer(stream);
    if (r->packets == packets) DeleteBuffers(r);
}

static NTSTATUS Allocate(ACXSTREAM stream, ULONG count, ULONG size, PACX_RTPACKET *result) {
    Recording *r = GetRecording(stream);
    *result = NULL;
    if (r->packets || !count || count > EL_MAX_PACKETS || size < 96 ||
        size > EL_MAX_PACKET_BYTES || size % sizeof(SHORT)) return STATUS_INVALID_PARAMETER;
    ULONG padded = (size + PAGE_SIZE - 1) & ~(PAGE_SIZE - 1);
    // Each MDL maps its own complete, freshly zeroed pages.
    r->packets = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(ACX_RTPACKET) * count, EL_TAG);
    if (!r->packets) return STATUS_INSUFFICIENT_RESOURCES;
    r->packetCount = count;
    r->packetBytes = size;
    for (ULONG i = 0; i < count; ++i) {
        PVOID data = ExAllocatePool2(POOL_FLAG_NON_PAGED, padded, EL_TAG);
        if (!data) goto failed;
        PMDL mdl = IoAllocateMdl(data, padded, FALSE, FALSE, NULL);
        if (!mdl) {
            ExFreePoolWithTag(data, EL_TAG);
            goto failed;
        }
        MmBuildMdlForNonPagedPool(mdl);
        PACX_RTPACKET p = &r->packets[i];
        ACX_RTPACKET_INIT(p);
        WDF_MEMORY_DESCRIPTOR_INIT_MDL(&p->RtPacketBuffer, mdl, padded);
        p->RtPacketOffset = i == 0 ? padded - size : 0;
        p->RtPacketSize = size;
    }
    *result = r->packets;
    return STATUS_SUCCESS;
failed:
    DeleteBuffers(r);
    return STATUS_INSUFFICIENT_RESOURCES;
}

// Always base the next deadline on elapsed samples. Rounding each individual
// delay would accumulate drift. A late DPC reanchors without a catch-up burst.
static LONGLONG Delay(Recording *r, ULONGLONG now) {
    ULONGLONG frames = ((r->completed + 1) * (r->packetBytes / 2)) - r->startFrames;
    ULONGLONG deadline = r->origin + (frames / EL_MIC_RATE) * r->frequency +
        ((frames % EL_MIC_RATE) * r->frequency) / EL_MIC_RATE;
    if (deadline <= now) {
        r->origin = now;
        r->startFrames = r->completed * (r->packetBytes / 2);
        deadline = now + (r->packetBytes / 2) * r->frequency / EL_MIC_RATE;
        el_clear(&r->mic->audio);
    }
    ULONGLONG hns = (deadline - now) * EL_HNS_PER_SEC / r->frequency;
    return -(LONGLONG)(hns ? hns : 1);
}

static VOID Tick(WDFTIMER timer) {
    ACXSTREAM stream = (ACXSTREAM)WdfTimerGetParentObject(timer);
    Recording *r = GetRecording(stream);
    Mic *m = r->mic;
    WdfSpinLockAcquire(m->guard);
    if (m->active != stream || !r->packets) {
        WdfSpinLockRelease(m->guard);
        return;
    }
    ULONGLONG index = r->completed++;
    PACX_RTPACKET p = &r->packets[index % r->packetCount];
    PUCHAR buffer = (PUCHAR)MmGetMdlVirtualAddress(p->RtPacketBuffer.u.MdlType.Mdl);
    el_read(&m->audio, (int16_t *)(buffer + p->RtPacketOffset), r->packetBytes / 2, KeQueryInterruptTime());
    ULONGLONG now = (ULONGLONG)KeQueryPerformanceCounter(NULL).QuadPart;
    r->lastStart = r->lastEnd;
    r->lastEnd = now;
    WdfSpinLockRelease(m->guard);
    NTSTATUS result = AcxRtStreamNotifyPacketComplete(stream, index, now);
    WdfSpinLockAcquire(m->guard);
    if (m->active == stream) {
        if (NT_SUCCESS(result)) {
            now = (ULONGLONG)KeQueryPerformanceCounter(NULL).QuadPart;
            WdfTimerStart(timer, Delay(r, now));
        } else {
            m->active = NULL;
            el_clear(&m->audio);
        }
    }
    WdfSpinLockRelease(m->guard);
}

static NTSTATUS Reset(ACXSTREAM stream) {
    Recording *r = GetRecording(stream);
    r->completed = r->lastStart = r->lastEnd = 0;
    return STATUS_SUCCESS;
}
static NTSTATUS ReleaseStream(ACXSTREAM stream) {
    StopTimer(stream);
    return STATUS_SUCCESS;
}
static NTSTATUS Pause(ACXSTREAM stream) {
    StopTimer(stream);
    return STATUS_SUCCESS;
}
static NTSTATUS Run(ACXSTREAM stream) {
    Recording *r = GetRecording(stream);
    Mic *m = r->mic;
    WdfSpinLockAcquire(m->guard);
    if (m->active || !r->packets) {
        WdfSpinLockRelease(m->guard);
        return STATUS_DEVICE_BUSY;
    }
    LARGE_INTEGER hz;
    r->origin = (ULONGLONG)KeQueryPerformanceCounter(&hz).QuadPart;
    r->frequency = (ULONGLONG)hz.QuadPart;
    r->startFrames = r->completed * (r->packetBytes / 2);
    r->lastEnd = r->origin;
    el_clear(&m->audio);
    m->active = stream;
    WdfTimerStart(r->timer, Delay(r, r->origin));
    WdfSpinLockRelease(m->guard);
    return STATUS_SUCCESS;
}
static NTSTATUS Latency(ACXSTREAM stream, PULONG fifo, PULONG delay) {
    UNREFERENCED_PARAMETER(stream);
    *fifo = 0;
    *delay = 400000; // 40 ms, two network frames.
    return STATUS_SUCCESS;
}
static NTSTATUS Index(ACXSTREAM stream, PULONG current) {
    Recording *r = GetRecording(stream);
    WdfSpinLockAcquire(r->mic->guard);
    *current = (ULONG)r->completed;
    WdfSpinLockRelease(r->mic->guard);
    return STATUS_SUCCESS;
}
static NTSTATUS Latest(ACXSTREAM stream, PULONG latest, PULONGLONG start, PBOOLEAN more) {
    Recording *r = GetRecording(stream);
    WdfSpinLockAcquire(r->mic->guard);
    ULONGLONG count = r->completed;
    *latest = count ? (ULONG)(count - 1) : 0;
    *start = r->lastStart;
    *more = FALSE;
    WdfSpinLockRelease(r->mic->guard);
    return count ? STATUS_SUCCESS : STATUS_DEVICE_NOT_READY;
}
static NTSTATUS Position(ACXSTREAM stream, PULONGLONG blocks, PULONGLONG qpc) {
    Recording *r = GetRecording(stream);
    WdfSpinLockAcquire(r->mic->guard);
    *blocks = r->completed * (r->packetBytes / 2);
    *qpc = r->lastEnd;
    WdfSpinLockRelease(r->mic->guard);
    return STATUS_SUCCESS;
}

static NTSTATUS NewStream(WDFDEVICE device, ACXCIRCUIT circuit, ACXPIN pin, PACXSTREAM_INIT init,
                          ACXDATAFORMAT format, const GUID *mode, ACXOBJECTBAG args) {
    UNREFERENCED_PARAMETER(pin);
    UNREFERENCED_PARAMETER(mode);
    UNREFERENCED_PARAMETER(args);
    const WAVEFORMATEX *wave = AcxDataFormatGetWaveFormatEx(format);
    if (!wave || wave->nChannels != 1 || wave->nSamplesPerSec != EL_MIC_RATE ||
        wave->wBitsPerSample != 16 || wave->nBlockAlign != 2) return STATUS_NO_MATCH;
    ACX_STREAM_CALLBACKS streamCallbacks;
    ACX_STREAM_CALLBACKS_INIT(&streamCallbacks);
    streamCallbacks.EvtAcxStreamPrepareHardware = Reset;
    streamCallbacks.EvtAcxStreamReleaseHardware = ReleaseStream;
    streamCallbacks.EvtAcxStreamRun = Run;
    streamCallbacks.EvtAcxStreamPause = Pause;
    CHECK(AcxStreamInitAssignAcxStreamCallbacks(init, &streamCallbacks));
    ACX_RT_STREAM_CALLBACKS rt;
    ACX_RT_STREAM_CALLBACKS_INIT(&rt);
    rt.EvtAcxStreamAllocateRtPackets = Allocate;
    rt.EvtAcxStreamFreeRtPackets = Free;
    rt.EvtAcxStreamGetHwLatency = Latency;
    rt.EvtAcxStreamGetCurrentPacket = Index;
    rt.EvtAcxStreamGetCapturePacket = Latest;
    rt.EvtAcxStreamGetPresentationPosition = Position;
    CHECK(AcxStreamInitAssignAcxRtStreamCallbacks(init, &rt));
    AcxStreamInitSetAcxRtStreamSupportsNotifications(init);
    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr, Recording);
    ACXSTREAM stream;
    CHECK(AcxRtStreamCreate(device, circuit, &attr, &init, &stream));
    Recording *r = GetRecording(stream);
    r->mic = GetMic(device);
    WDF_TIMER_CONFIG timer;
    WDF_TIMER_CONFIG_INIT(&timer, Tick);
    timer.AutomaticSerialization = FALSE;
    timer.UseHighResolutionTimer = TRUE;
    WDF_OBJECT_ATTRIBUTES_INIT(&attr);
    attr.ParentObject = stream;
    return WdfTimerCreate(&timer, &attr, &r->timer);
}

static NTSTATUS BuildCircuit(WDFDEVICE device, Mic *mic) {
    DECLARE_CONST_UNICODE_STRING(name, EL_MIC_KS_NAME);
    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT(&attr);
    PACXCIRCUIT_INIT init = AcxCircuitInitAllocate(device);
    if (!init) return STATUS_INSUFFICIENT_RESOURCES;
    AcxCircuitInitSetComponentId(init, &componentId);
    AcxCircuitInitSetCircuitType(init, AcxCircuitTypeCapture);
    NTSTATUS result = AcxCircuitInitAssignName(init, &name);
    if (NT_SUCCESS(result)) result = AcxCircuitInitAssignProperties(init, controls, RTL_NUMBER_OF(controls));
    if (NT_SUCCESS(result)) result = AcxCircuitInitAssignAcxCreateStreamCallback(init, NewStream);
    if (NT_SUCCESS(result)) result = AcxCircuitCreate(device, &attr, &init, &mic->circuit);
    if (init) AcxCircuitInitFree(init);
    if (!NT_SUCCESS(result)) return result;

    ACXPIN pins[2];
    ACX_PIN_CONFIG pin;
    ACX_PIN_CONFIG_INIT(&pin);
    pin.Type = AcxPinTypeSource;
    pin.Communication = AcxPinCommunicationSink;
    pin.Category = &audioCategory;
    CHECK(AcxPinCreate(mic->circuit, &attr, &pin, &pins[0]));
    ACX_PIN_CONFIG_INIT(&pin);
    pin.Type = AcxPinTypeSink;
    pin.Communication = AcxPinCommunicationNone;
    pin.Category = &microphonePin;
    CHECK(AcxPinCreate(mic->circuit, &attr, &pin, &pins[1]));
    ACX_JACK_CONFIG jack;
    ACX_JACK_CONFIG_INIT(&jack);
    jack.Description.ChannelMapping = SPEAKER_FRONT_CENTER;
    jack.Description.ConnectionType = AcxConnTypeAtapiInternal;
    jack.Description.GeoLocation = AcxGeoLocFront;
    jack.Description.GenLocation = AcxGenLocPrimaryBox;
    jack.Description.PortConnection = AcxPortConnIntegratedDevice;
    ACXJACK input;
    CHECK(AcxJackCreate(pins[1], &attr, &jack, &input));
    CHECK(AcxPinAddJacks(pins[1], &input, 1));
    CHECK(AcxCircuitAddPins(mic->circuit, pins, 2));

    KSDATAFORMAT_WAVEFORMATEXTENSIBLE pcm = {0};
    pcm.DataFormat.FormatSize = sizeof(pcm);
    pcm.DataFormat.SampleSize = 2;
    pcm.DataFormat.MajorFormat = audioMedia;
    pcm.DataFormat.SubFormat = pcmMedia;
    pcm.DataFormat.Specifier = waveMedia;
    pcm.WaveFormatExt.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE;
    pcm.WaveFormatExt.Format.nChannels = 1;
    pcm.WaveFormatExt.Format.nSamplesPerSec = EL_MIC_RATE;
    pcm.WaveFormatExt.Format.nAvgBytesPerSec = EL_MIC_RATE * 2;
    pcm.WaveFormatExt.Format.nBlockAlign = 2;
    pcm.WaveFormatExt.Format.wBitsPerSample = 16;
    pcm.WaveFormatExt.Format.cbSize = sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX);
    pcm.WaveFormatExt.Samples.wValidBitsPerSample = 16;
    pcm.WaveFormatExt.dwChannelMask = SPEAKER_FRONT_CENTER;
    pcm.WaveFormatExt.SubFormat = pcmMedia;
    ACX_DATAFORMAT_CONFIG config;
    ACX_DATAFORMAT_CONFIG_INIT_KS(&config, &pcm);
    ACXDATAFORMAT format;
    attr.ParentObject = mic->circuit;
    CHECK(AcxDataFormatCreate(device, &attr, &config, &format));
    ACXDATAFORMATLIST list = AcxPinGetRawDataFormatList(pins[0]);
    if (!list) return STATUS_INVALID_DEVICE_STATE;
    CHECK(AcxDataFormatListAddDataFormat(list, format));
    return AcxDataFormatListAssignDefaultDataFormat(list, format);
}

static NTSTATUS Prepare(WDFDEVICE device, WDFCMRESLIST raw, WDFCMRESLIST translated) {
    UNREFERENCED_PARAMETER(raw);
    UNREFERENCED_PARAMETER(translated);
    return AcxDeviceAddCircuit(device, GetMic(device)->circuit);
}

static NTSTATUS Release(WDFDEVICE device, WDFCMRESLIST translated) {
    UNREFERENCED_PARAMETER(translated);
    return AcxDeviceRemoveCircuit(device, GetMic(device)->circuit);
}

static NTSTATUS Add(WDFDRIVER driver, PWDFDEVICE_INIT init) {
    UNREFERENCED_PARAMETER(driver);
    ACX_DEVICEINIT_CONFIG first;
    ACX_DEVICEINIT_CONFIG_INIT(&first);
    CHECK(AcxDeviceInitInitialize(init, &first));
    WDF_PNPPOWER_EVENT_CALLBACKS pnp;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnp);
    pnp.EvtDevicePrepareHardware = Prepare;
    pnp.EvtDeviceReleaseHardware = Release;
    WdfDeviceInitSetPnpPowerEventCallbacks(init, &pnp);
    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr, Mic);
    WDFDEVICE device;
    CHECK(WdfDeviceCreate(&init, &attr, &device));
    ACX_DEVICE_CONFIG config;
    ACX_DEVICE_CONFIG_INIT(&config);
    CHECK(AcxDeviceInitialize(device, &config));
    Mic *mic = GetMic(device);
    WDF_OBJECT_ATTRIBUTES_INIT(&attr);
    attr.ParentObject = device;
    CHECK(WdfSpinLockCreate(&attr, &mic->guard));
    return BuildCircuit(device, mic);
}

NTSTATUS DriverEntry(PDRIVER_OBJECT object, PUNICODE_STRING registry) {
    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config, Add);
    config.DriverPoolTag = EL_TAG;
    WDFDRIVER driver;
    CHECK(WdfDriverCreate(object, registry, WDF_NO_OBJECT_ATTRIBUTES, &config, &driver));
    ACX_DRIVER_CONFIG audio;
    ACX_DRIVER_CONFIG_INIT(&audio);
    return AcxDriverInitialize(driver, &audio);
}
