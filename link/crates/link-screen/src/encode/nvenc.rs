//! H.264 on an NVIDIA graphics card, called directly: the driver's own
//! `nvEncodeAPI64.dll` (part of every NVIDIA driver; nothing is downloaded or
//! shipped) takes a Direct3D 11 NV12 texture and hands the encoded picture back in
//! the same call. Through Media Foundation the same encoder hands picture N back
//! only when picture N+1 goes in (one picture interval of delay by design), which
//! is why this path comes first on NVIDIA cards (see `encode::mf` for the rest).
//!
//! Set for a game picture on a home network (the recipe game-streaming hosts use;
//! our own code): the fastest preset with ultra-low-latency tuning, constant
//! bitrate with a buffer of one picture (a hard picture goes soft for a moment
//! instead of late), no B pictures and no lookahead, an endless group of pictures
//! with a key picture only when asked, one slice, High profile, BT.709 limited
//! range signalled in the stream, SPS and PPS in front of every key picture.
//!
//! The structure layouts below are our own declarations of NVIDIA's interface
//! (Video Codec SDK interface 12.1, driver 531.61 or newer), written from the
//! MIT-licensed interface header (`link/third-party`, CREDITS.md). Their sizes are
//! checked at compile time against that header's (measured with this PC's C
//! compiler: `docs/screen-latency.md`).

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;

use anyhow::{anyhow, bail};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Interface, s, w};

use super::Encoded;

const API_MAJOR: u32 = 12;
const API_MINOR: u32 = 1;
const API_VERSION: u32 = API_MAJOR | (API_MINOR << 24);

const fn struct_ver(v: u32) -> u32 {
    API_VERSION | (v << 16) | (0x7 << 28)
}
/// Set on the versions of the larger structures.
const HI: u32 = 1 << 31;

const INFINITE_GOP: u32 = 0xffff_ffff;
const RC_CBR: u32 = 0x2;
const TWO_PASS_QUARTER: u32 = 0x1;
const TUNING_ULTRA_LOW_LATENCY: u32 = 3;
const DEVICE_DIRECTX: u32 = 0;
const RESOURCE_DIRECTX: u32 = 0;
const INPUT_IMAGE: u32 = 0;
const BUFFER_NV12: u32 = 0x1;
const PIC_STRUCT_FRAME: u32 = 0x1;
const PIC_TYPE_IDR: u32 = 0x3;
const PIC_TYPE_I: u32 = 0x2;
const PIC_FLAG_FORCEIDR: u32 = 0x2;
const PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
const ENTROPY_CABAC: u32 = 1;
const FRAME_FIELD_MODE_FRAME: u32 = 1;

const SUCCESS: u32 = 0;

fn status_name(s: u32) -> &'static str {
    match s {
        0 => "success",
        1 => "no encode device",
        2 => "unsupported device",
        3 => "invalid encoder device",
        4 => "invalid device",
        5 => "the device no longer exists",
        6 => "invalid pointer",
        7 => "invalid event",
        8 => "invalid parameter",
        9 => "invalid call",
        10 => "out of memory",
        11 => "encoder not initialised",
        12 => "unsupported parameter",
        13 => "lock busy",
        14 => "not enough buffer",
        15 => "the driver is too old for this interface",
        16 => "map failed",
        17 => "needs more input",
        18 => "encoder busy",
        20 => "generic error",
        21 => "incompatible client key (too many encoder sessions)",
        22 => "unimplemented",
        23 => "resource register failed",
        24 => "resource not registered",
        25 => "resource not mapped",
        _ => "unknown error",
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const CODEC_H264: Guid = Guid {
    d1: 0x6bc8_2762,
    d2: 0x4e63,
    d3: 0x4ca4,
    d4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};
const PROFILE_HIGH: Guid = Guid {
    d1: 0xe7cb_c309,
    d2: 0x4f7a,
    d3: 0x4b89,
    d4: [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
};
/// Preset P1: the fastest.
const PRESET_P1: Guid = Guid {
    d1: 0xfc0a_8d3e,
    d2: 0x45f8,
    d3: 0x4cf8,
    d4: [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Qp {
    inter_p: u32,
    inter_b: u32,
    intra: u32,
}

/// Rate control. `flags` bits: 0 min QP, 1 max QP, 2 initial QP, 3 spatial AQ,
/// 5 lookahead, 8 temporal AQ, 9 zero reorder delay, 10 non-reference P.
#[repr(C)]
#[derive(Clone, Copy)]
struct RcParams {
    version: u32,
    rate_control_mode: u32,
    const_qp: Qp,
    average_bit_rate: u32,
    max_bit_rate: u32,
    vbv_buffer_size: u32,
    vbv_initial_delay: u32,
    flags: u32,
    min_qp: Qp,
    max_qp: Qp,
    initial_rc_qp: Qp,
    temporal_layer_idx_mask: u32,
    temporal_layer_qp: [u8; 8],
    target_quality: u8,
    target_quality_lsb: u8,
    lookahead_depth: u16,
    low_delay_key_frame_scale: u8,
    y_dc_qp_index_offset: i8,
    u_dc_qp_index_offset: i8,
    v_dc_qp_index_offset: i8,
    qp_map_mode: u32,
    multi_pass: u32,
    alpha_layer_bitrate_ratio: u32,
    cb_qp_index_offset: i8,
    cr_qp_index_offset: i8,
    reserved2: u16,
    reserved: [u32; 4],
}

const RC_FLAG_AQ: u32 = 1 << 3;
const RC_FLAG_LOOKAHEAD: u32 = 1 << 5;
const RC_FLAG_TEMPORAL_AQ: u32 = 1 << 8;
const RC_FLAG_ZERO_REORDER_DELAY: u32 = 1 << 9;
const RC_FLAG_NON_REF_P: u32 = 1 << 10;

#[repr(C)]
#[derive(Clone, Copy)]
struct H264Vui {
    overscan_info_present_flag: u32,
    overscan_info: u32,
    video_signal_type_present_flag: u32,
    video_format: u32,
    video_full_range_flag: u32,
    colour_description_present_flag: u32,
    colour_primaries: u32,
    transfer_characteristics: u32,
    colour_matrix: u32,
    chroma_sample_location_flag: u32,
    chroma_sample_location_top: u32,
    chroma_sample_location_bot: u32,
    bitstream_restriction_flag: u32,
    timing_info_present_flag: u32,
    num_unit_in_ticks: u32,
    time_scale: u32,
    reserved: [u32; 12],
}

/// H.264 settings. `flags` bits: 6 access unit delimiters, 7 no SPS/PPS,
/// 10 intra refresh, 12 SPS and PPS with every key picture, 17 filler data.
#[repr(C)]
#[derive(Clone, Copy)]
struct ConfigH264 {
    flags: u32,
    level: u32,
    idr_period: u32,
    separate_colour_plane_flag: u32,
    disable_deblocking_filter_idc: u32,
    num_temporal_layers: u32,
    sps_id: u32,
    pps_id: u32,
    adaptive_transform_mode: u32,
    fmo_mode: u32,
    bdirect_mode: u32,
    entropy_coding_mode: u32,
    stereo_mode: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames: u32,
    slice_mode: u32,
    slice_mode_data: u32,
    vui: H264Vui,
    ltr_num_frames: u32,
    ltr_trust_mode: u32,
    chroma_format_idc: u32,
    max_temporal_layers: u32,
    use_b_frames_as_ref: u32,
    num_ref_l0: u32,
    num_ref_l1: u32,
    reserved1: [u32; 267],
    reserved2: [*mut c_void; 64],
}

const H264_FLAG_OUTPUT_AUD: u32 = 1 << 6;
const H264_FLAG_DISABLE_SPSPPS: u32 = 1 << 7;
const H264_FLAG_INTRA_REFRESH: u32 = 1 << 10;
const H264_FLAG_REPEAT_SPSPPS: u32 = 1 << 12;
const H264_FLAG_FILLER_DATA: u32 = 1 << 17;

/// The codec settings union: only the H.264 arm is used here; `size` keeps the
/// union as large as the header's (its HEVC and AV1 arms).
#[repr(C)]
#[derive(Clone, Copy)]
union CodecConfig {
    h264: ConfigH264,
    size: [u64; CODEC_CONFIG_SIZE / 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Config {
    version: u32,
    profile_guid: Guid,
    gop_length: u32,
    frame_interval_p: i32,
    mono_chrome_encoding: u32,
    frame_field_mode: u32,
    mv_precision: u32,
    rc_params: RcParams,
    codec: CodecConfig,
    reserved: [u32; 278],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MeHintCounts {
    bits: u32,
    reserved1: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InitializeParams {
    version: u32,
    encode_guid: Guid,
    preset_guid: Guid,
    encode_width: u32,
    encode_height: u32,
    dar_width: u32,
    dar_height: u32,
    frame_rate_num: u32,
    frame_rate_den: u32,
    enable_encode_async: u32,
    enable_ptd: u32,
    flags: u32,
    priv_data_size: u32,
    priv_data: *mut c_void,
    encode_config: *mut Config,
    max_encode_width: u32,
    max_encode_height: u32,
    max_me_hint_counts_per_block: [MeHintCounts; 2],
    tuning_info: u32,
    buffer_format: u32,
    num_state_buffers: u32,
    output_stats_level: u32,
    reserved: [u32; 285],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
struct ReconfigureParams {
    version: u32,
    re_init_encode_params: InitializeParams,
    /// Bit 0 reset the encoder, bit 1 force a key picture.
    flags: u32,
}

#[repr(C)]
struct PresetConfig {
    version: u32,
    preset_cfg: Config,
    reserved1: [u32; 255],
    reserved2: [*mut c_void; 64],
}

/// The per-picture codec union: nothing in it is set here (all zero).
#[repr(C)]
#[derive(Clone, Copy)]
struct CodecPicParams {
    size: [u64; CODEC_PIC_PARAMS_SIZE / 8],
}

#[repr(C)]
struct PicParams {
    version: u32,
    input_width: u32,
    input_height: u32,
    input_pitch: u32,
    encode_pic_flags: u32,
    frame_idx: u32,
    input_time_stamp: u64,
    input_duration: u64,
    input_buffer: *mut c_void,
    output_bitstream: *mut c_void,
    completion_event: *mut c_void,
    buffer_fmt: u32,
    picture_struct: u32,
    picture_type: u32,
    codec_pic_params: CodecPicParams,
    me_hint_counts_per_block: [MeHintCounts; 2],
    me_external_hints: *mut c_void,
    reserved1: [u32; 6],
    reserved2: [*mut c_void; 2],
    qp_delta_map: *mut i8,
    qp_delta_map_size: u32,
    reserved_bit_fields: u32,
    me_hint_ref_pic_dist: [u16; 2],
    alpha_buffer: *mut c_void,
    me_external_sb_hints: *mut c_void,
    me_sb_hints_count: u32,
    state_buffer_idx: u32,
    output_recon_buffer: *mut c_void,
    reserved3: [u32; 284],
    reserved4: [*mut c_void; 57],
}

#[repr(C)]
struct LockBitstream {
    version: u32,
    /// Bit 0: don't wait.
    flags: u32,
    output_bitstream: *mut c_void,
    slice_offsets: *mut u32,
    frame_idx: u32,
    hw_encode_status: u32,
    num_slices: u32,
    bitstream_size_in_bytes: u32,
    output_time_stamp: u64,
    output_duration: u64,
    bitstream_buffer_ptr: *mut c_void,
    picture_type: u32,
    picture_struct: u32,
    frame_avg_qp: u32,
    frame_satd: u32,
    ltr_frame_idx: u32,
    ltr_frame_bitmap: u32,
    temporal_id: u32,
    intra_mb_count: u32,
    inter_mb_count: u32,
    average_mvx: i32,
    average_mvy: i32,
    alpha_layer_size_in_bytes: u32,
    output_stats_ptr_size: u32,
    output_stats_ptr: *mut c_void,
    frame_idx_display: u32,
    reserved1: [u32; 220],
    reserved2: [*mut c_void; 63],
    reserved_internal: [u32; 8],
}

#[repr(C)]
struct MapInputResource {
    version: u32,
    sub_resource_index: u32,
    input_resource: *mut c_void,
    registered_resource: *mut c_void,
    mapped_resource: *mut c_void,
    mapped_buffer_fmt: u32,
    reserved1: [u32; 251],
    reserved2: [*mut c_void; 63],
}

#[repr(C)]
struct RegisterResource {
    version: u32,
    resource_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    sub_resource_index: u32,
    resource_to_register: *mut c_void,
    registered_resource: *mut c_void,
    buffer_format: u32,
    buffer_usage: u32,
    input_fence_point: *mut c_void,
    chroma_offset: [u32; 2],
    reserved1: [u32; 245],
    reserved2: [*mut c_void; 61],
}

#[repr(C)]
struct CreateBitstreamBuffer {
    version: u32,
    size: u32,
    memory_heap: u32,
    reserved: u32,
    bitstream_buffer: *mut c_void,
    bitstream_buffer_ptr: *mut c_void,
    reserved1: [u32; 58],
    reserved2: [*mut c_void; 64],
}

#[repr(C)]
struct OpenSessionExParams {
    version: u32,
    device_type: u32,
    device: *mut c_void,
    reserved: *mut c_void,
    api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

type Status = u32;
type Slot = *mut c_void;

/// The driver's functions, in the header's order. Only the ones used are typed.
#[repr(C)]
struct FunctionList {
    version: u32,
    reserved: u32,
    open_encode_session: Slot,
    get_encode_guid_count: Slot,
    get_encode_profile_guid_count: Slot,
    get_encode_profile_guids: Slot,
    get_encode_guids: Slot,
    get_input_format_count: Slot,
    get_input_formats: Slot,
    get_encode_caps: Slot,
    get_encode_preset_count: Slot,
    get_encode_preset_guids: Slot,
    get_encode_preset_config: Slot,
    initialize_encoder:
        Option<unsafe extern "system" fn(enc: *mut c_void, p: *mut InitializeParams) -> Status>,
    create_input_buffer: Slot,
    destroy_input_buffer: Slot,
    create_bitstream_buffer: Option<
        unsafe extern "system" fn(enc: *mut c_void, p: *mut CreateBitstreamBuffer) -> Status,
    >,
    destroy_bitstream_buffer:
        Option<unsafe extern "system" fn(enc: *mut c_void, buf: *mut c_void) -> Status>,
    encode_picture:
        Option<unsafe extern "system" fn(enc: *mut c_void, p: *mut PicParams) -> Status>,
    lock_bitstream:
        Option<unsafe extern "system" fn(enc: *mut c_void, p: *mut LockBitstream) -> Status>,
    unlock_bitstream:
        Option<unsafe extern "system" fn(enc: *mut c_void, buf: *mut c_void) -> Status>,
    lock_input_buffer: Slot,
    unlock_input_buffer: Slot,
    get_encode_stats: Slot,
    get_sequence_params: Slot,
    register_async_event: Slot,
    unregister_async_event: Slot,
    map_input_resource:
        Option<unsafe extern "system" fn(enc: *mut c_void, p: *mut MapInputResource) -> Status>,
    unmap_input_resource:
        Option<unsafe extern "system" fn(enc: *mut c_void, mapped: *mut c_void) -> Status>,
    destroy_encoder: Option<unsafe extern "system" fn(enc: *mut c_void) -> Status>,
    invalidate_ref_frames: Slot,
    open_encode_session_ex: Option<
        unsafe extern "system" fn(p: *mut OpenSessionExParams, enc: *mut *mut c_void) -> Status,
    >,
    register_resource:
        Option<unsafe extern "system" fn(enc: *mut c_void, p: *mut RegisterResource) -> Status>,
    unregister_resource:
        Option<unsafe extern "system" fn(enc: *mut c_void, registered: *mut c_void) -> Status>,
    reconfigure_encoder:
        Option<unsafe extern "system" fn(enc: *mut c_void, p: *mut ReconfigureParams) -> Status>,
    reserved1: Slot,
    create_mv_buffer: Slot,
    destroy_mv_buffer: Slot,
    run_motion_estimation_only: Slot,
    get_last_error_string: Option<unsafe extern "system" fn(enc: *mut c_void) -> *const c_char>,
    set_io_cuda_streams: Slot,
    get_encode_preset_config_ex: Option<
        unsafe extern "system" fn(
            enc: *mut c_void,
            encode_guid: Guid,
            preset_guid: Guid,
            tuning_info: u32,
            p: *mut PresetConfig,
        ) -> Status,
    >,
    get_sequence_param_ex: Slot,
    restore_encoder_state: Slot,
    lookahead_picture: Slot,
    reserved2: [Slot; 275],
}

// The sizes of the header's structures on 64-bit Windows (`layout.c` built with
// Visual C++ against NVIDIA's header): a wrong field above fails the build here
// instead of crashing in the driver.
const CODEC_CONFIG_SIZE: usize = 1792;
const CODEC_PIC_PARAMS_SIZE: usize = 1552;
const _: () = {
    assert!(std::mem::offset_of!(FunctionList, encode_picture) == 136);
    assert!(std::mem::offset_of!(FunctionList, open_encode_session_ex) == 240);
    assert!(std::mem::offset_of!(FunctionList, get_last_error_string) == 304);
    assert!(std::mem::offset_of!(FunctionList, get_encode_preset_config_ex) == 320);
    assert!(std::mem::offset_of!(ConfigH264, entropy_coding_mode) == 44);
    assert!(std::mem::offset_of!(ConfigH264, slice_mode) == 64);
    assert!(std::mem::offset_of!(ConfigH264, num_ref_l0) == 204);
    assert!(std::mem::offset_of!(RcParams, low_delay_key_frame_scale) == 92);
    assert!(std::mem::offset_of!(RcParams, multi_pass) == 100);
    assert!(std::mem::offset_of!(PicParams, input_buffer) == 40);
    assert!(std::mem::offset_of!(PicParams, buffer_fmt) == 64);
    assert!(std::mem::offset_of!(PicParams, me_external_hints) == 1664);
    assert!(std::mem::offset_of!(PicParams, output_recon_buffer) == 1760);
    assert!(std::mem::offset_of!(LockBitstream, bitstream_size_in_bytes) == 36);
    assert!(std::mem::offset_of!(MapInputResource, mapped_resource) == 24);
    assert!(std::mem::offset_of!(MapInputResource, mapped_buffer_fmt) == 32);
    assert!(std::mem::offset_of!(RegisterResource, resource_to_register) == 24);
    assert!(std::mem::offset_of!(RegisterResource, buffer_format) == 40);
    assert!(std::mem::offset_of!(CreateBitstreamBuffer, bitstream_buffer) == 16);
    assert!(std::mem::offset_of!(OpenSessionExParams, api_version) == 24);
    assert!(std::mem::offset_of!(PresetConfig, preset_cfg) == 8);
    assert!(std::mem::offset_of!(ReconfigureParams, re_init_encode_params) == 8);
    assert!(size_of::<Guid>() == 16);
    assert!(size_of::<RcParams>() == 128);
    assert!(size_of::<H264Vui>() == 112);
    assert!(size_of::<ConfigH264>() == 1792);
    assert!(size_of::<CodecConfig>() == CODEC_CONFIG_SIZE);
    assert!(size_of::<Config>() == 3584);
    assert!(size_of::<InitializeParams>() == 1808);
    assert!(size_of::<ReconfigureParams>() == 1824);
    assert!(size_of::<PresetConfig>() == 5128);
    assert!(size_of::<CodecPicParams>() == CODEC_PIC_PARAMS_SIZE);
    assert!(size_of::<PicParams>() == 3360);
    assert!(size_of::<LockBitstream>() == 1552);
    assert!(size_of::<MapInputResource>() == 1544);
    assert!(size_of::<RegisterResource>() == 1536);
    assert!(size_of::<CreateBitstreamBuffer>() == 776);
    assert!(size_of::<OpenSessionExParams>() == 1552);
    assert!(size_of::<FunctionList>() == 2552);
    assert!(std::mem::offset_of!(Config, rc_params) == 40);
    assert!(std::mem::offset_of!(Config, codec) == 168);
    assert!(std::mem::offset_of!(ConfigH264, vui) == 72);
    assert!(std::mem::offset_of!(InitializeParams, encode_config) == 88);
    assert!(std::mem::offset_of!(InitializeParams, tuning_info) == 136);
    assert!(std::mem::offset_of!(PicParams, codec_pic_params) == 80);
    assert!(std::mem::offset_of!(LockBitstream, bitstream_buffer_ptr) == 56);
    assert!(std::mem::offset_of!(LockBitstream, picture_type) == 64);
};

/// The driver's library, loaded once and kept.
struct Api {
    fns: FunctionList,
    /// The newest interface the driver has, as (major, minor).
    driver: (u32, u32),
}

// SAFETY: the table holds plain function pointers into a library that stays
// loaded for the life of the process; it is never changed after loading.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(|e| e.clone())
}

fn load() -> Result<Api, String> {
    // SAFETY: loads NVIDIA's encoder library from System32 only (never from the
    // program's folder or the search path) and looks up its two documented
    // entry points; the library is never unloaded.
    unsafe {
        let lib: HMODULE =
            LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| "no NVIDIA encoder library on this computer".to_string())?;
        let max = GetProcAddress(lib, s!("NvEncodeAPIGetMaxSupportedVersion"))
            .ok_or("the NVIDIA encoder library has no version function")?;
        let create = GetProcAddress(lib, s!("NvEncodeAPICreateInstance"))
            .ok_or("the NVIDIA encoder library has no create function")?;
        let max: unsafe extern "system" fn(*mut u32) -> Status = std::mem::transmute(max);
        let create: unsafe extern "system" fn(*mut FunctionList) -> Status =
            std::mem::transmute(create);
        let mut v = 0u32;
        let st = max(&mut v);
        if st != SUCCESS {
            return Err(format!(
                "NVIDIA's encoder didn't say its version ({})",
                status_name(st)
            ));
        }
        let driver = (v >> 4, v & 0xf);
        if driver < (API_MAJOR, API_MINOR) {
            return Err(format!(
                "the NVIDIA driver is too old for direct encoding (it has interface {}.{}, {API_MAJOR}.{API_MINOR} is needed: driver 531.61 or newer)",
                driver.0, driver.1
            ));
        }
        let mut fns: FunctionList = std::mem::zeroed();
        fns.version = struct_ver(2);
        let st = create(&mut fns);
        if st != SUCCESS {
            return Err(format!(
                "NVIDIA's encoder didn't start ({})",
                status_name(st)
            ));
        }
        Ok(Api { fns, driver })
    }
}

/// NVIDIA's encoder can be called directly on this computer (the driver is new
/// enough); says why not otherwise. Opening a session can still fail (no NVIDIA
/// card drives the screen, too many sessions).
pub fn available() -> Result<(), String> {
    api().map(|_| ())
}

/// The driver's interface version, as "13.0", when the library loads.
pub fn driver_interface() -> Option<String> {
    api().ok().map(|a| format!("{}.{}", a.driver.0, a.driver.1))
}

macro_rules! call {
    ($api:expr, $f:ident ( $($a:expr),* )) => {{
        match $api.fns.$f {
            // SAFETY: a function of the driver's table, called with the session it
            // made and structures of the sizes checked above.
            Some(f) => unsafe { f($($a),*) },
            None => 22,
        }
    }};
}

/// Whether NVIDIA's driver takes an encoder session on `device` (a Direct3D 11
/// device on an NVIDIA card): opens one and closes it at once. Library loading
/// alone ([`available`]) doesn't say: cards without an encoder (a GT 1030, say)
/// load the same library and refuse here.
pub fn session_opens(device: &ID3D11Device) -> Result<(), String> {
    let api = api()?;
    // SAFETY: zeroed plain-data structure filled in below.
    let mut open: OpenSessionExParams = unsafe { std::mem::zeroed() };
    open.version = struct_ver(1);
    open.device_type = DEVICE_DIRECTX;
    open.device = device.as_raw();
    open.api_version = API_VERSION;
    let mut enc: *mut c_void = std::ptr::null_mut();
    let st = call!(api, open_encode_session_ex(&mut open, &mut enc));
    if !enc.is_null() {
        let _ = call!(api, destroy_encoder(enc));
    }
    if st != SUCCESS || enc.is_null() {
        return Err(format!(
            "NVIDIA's encoder didn't open on this card ({})",
            status_name(st)
        ));
    }
    Ok(())
}

/// One encoder session on a Direct3D 11 device of an NVIDIA card.
pub struct Nvenc {
    api: &'static Api,
    enc: *mut c_void,
    bitstream: *mut c_void,
    /// Registered input textures: (the texture, NVENC's handle).
    inputs: Vec<(ID3D11Texture2D, *mut c_void)>,
    init: InitializeParams,
    config: Box<Config>,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    n: u64,
    level_idc: u8,
    /// This session's place on the direct way (last: given back after the session).
    _place: super::route::Place,
}

// SAFETY: a session is used from one thread at a time (the picture thread); the
// driver allows calling a session from any one thread.
unsafe impl Send for Nvenc {}

impl Nvenc {
    /// Opens a session on `device` (which must be on an NVIDIA card) for NV12
    /// pictures of `width` x `height` at `fps`, `bitrate` bits a second.
    pub fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
    ) -> anyhow::Result<Nvenc> {
        anyhow::ensure!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "H.264 needs even picture sides"
        );
        let api = api().map_err(|e| anyhow!(e))?;
        // Not in a program that uses a card's encoder through Windows: the driver
        // would refuse the session (see `route`).
        let place = super::route::ROUTES
            .enter(super::route::Route::Direct)
            .ok_or_else(|| anyhow!("this program uses the card's encoder through Windows"))?;
        let fps = fps.clamp(1, 240);
        // SAFETY: zeroed plain-data structures filled in below.
        let mut open: OpenSessionExParams = unsafe { std::mem::zeroed() };
        open.version = struct_ver(1);
        open.device_type = DEVICE_DIRECTX;
        open.device = device.as_raw();
        open.api_version = API_VERSION;
        let mut enc: *mut c_void = std::ptr::null_mut();
        let st = call!(api, open_encode_session_ex(&mut open, &mut enc));
        if st != SUCCESS || enc.is_null() {
            if !enc.is_null() {
                let _ = call!(api, destroy_encoder(enc));
            }
            bail!(
                "NVIDIA's encoder didn't open on this card ({})",
                status_name(st)
            );
        }
        let mut me = Nvenc {
            api,
            enc,
            bitstream: std::ptr::null_mut(),
            inputs: Vec::new(),
            // SAFETY: zeroed plain data.
            init: unsafe { std::mem::zeroed() },
            config: Box::new(unsafe { std::mem::zeroed() }),
            width,
            height,
            fps,
            bitrate,
            n: 0,
            level_idc: 0,
            _place: place,
        };
        // From here `me` closes the session when dropped.
        // SAFETY: zeroed plain data; the driver fills `preset_cfg`.
        let mut preset: Box<PresetConfig> = Box::new(unsafe { std::mem::zeroed() });
        preset.version = struct_ver(4) | HI;
        preset.preset_cfg.version = struct_ver(8) | HI;
        let st = call!(
            api,
            get_encode_preset_config_ex(
                enc,
                CODEC_H264,
                PRESET_P1,
                TUNING_ULTRA_LOW_LATENCY,
                &mut *preset
            )
        );
        if st != SUCCESS {
            bail!(
                "NVIDIA's encoder has no low-latency preset: {}",
                me.error(st)
            );
        }
        *me.config = preset.preset_cfg;
        let c = &mut *me.config;
        c.version = struct_ver(8) | HI;
        c.profile_guid = PROFILE_HIGH;
        c.gop_length = INFINITE_GOP;
        c.frame_interval_p = 1;
        c.frame_field_mode = FRAME_FIELD_MODE_FRAME;
        set_rate(&mut c.rc_params, bitrate, fps);
        // SAFETY: the H.264 arm is the one this session uses (the driver filled it).
        let h = unsafe { &mut c.codec.h264 };
        h.idr_period = INFINITE_GOP;
        h.flags |= H264_FLAG_REPEAT_SPSPPS;
        h.flags &= !(H264_FLAG_OUTPUT_AUD
            | H264_FLAG_DISABLE_SPSPPS
            | H264_FLAG_INTRA_REFRESH
            | H264_FLAG_FILLER_DATA);
        h.entropy_coding_mode = ENTROPY_CABAC;
        h.slice_mode = 3;
        h.slice_mode_data = 1;
        h.chroma_format_idc = 1;
        // BT.709, limited range: what the colour conversion in front makes.
        h.vui.video_signal_type_present_flag = 1;
        h.vui.video_format = 5;
        h.vui.video_full_range_flag = 0;
        h.vui.colour_description_present_flag = 1;
        h.vui.colour_primaries = 1;
        h.vui.transfer_characteristics = 1;
        h.vui.colour_matrix = 1;

        let i = &mut me.init;
        i.version = struct_ver(6) | HI;
        i.encode_guid = CODEC_H264;
        i.preset_guid = PRESET_P1;
        i.tuning_info = TUNING_ULTRA_LOW_LATENCY;
        i.encode_width = width;
        i.encode_height = height;
        i.dar_width = width;
        i.dar_height = height;
        i.max_encode_width = width;
        i.max_encode_height = height;
        i.frame_rate_num = fps;
        i.frame_rate_den = 1;
        i.enable_encode_async = 0;
        i.enable_ptd = 1;
        i.encode_config = &mut *me.config;
        let st = call!(api, initialize_encoder(enc, &mut me.init));
        if st != SUCCESS {
            bail!("NVIDIA's encoder refused the settings: {}", me.error(st));
        }
        // SAFETY: zeroed plain data.
        let mut bs: CreateBitstreamBuffer = unsafe { std::mem::zeroed() };
        bs.version = struct_ver(1);
        let st = call!(api, create_bitstream_buffer(enc, &mut bs));
        if st != SUCCESS || bs.bitstream_buffer.is_null() {
            bail!("NVIDIA's encoder gave no output buffer: {}", me.error(st));
        }
        me.bitstream = bs.bitstream_buffer;
        me.level_idc = super::mf::level_idc(width, height, fps);
        me._place.opened();
        Ok(me)
    }

    fn error(&self, st: Status) -> String {
        let detail = match self.api.fns.get_last_error_string {
            // SAFETY: the driver returns a NUL-terminated string it owns (or null).
            Some(f) => unsafe {
                let p = f(self.enc);
                if p.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(p).to_string_lossy().trim().to_string()
                }
            },
            None => String::new(),
        };
        if detail.is_empty() {
            status_name(st).to_string()
        } else {
            format!("{} ({detail})", status_name(st))
        }
    }

    /// Makes `tex` (NV12, this session's size, on this session's device) an input.
    /// Returns its number for [`Nvenc::encode`].
    pub fn register(&mut self, tex: &ID3D11Texture2D) -> anyhow::Result<usize> {
        // SAFETY: zeroed plain data.
        let mut r: RegisterResource = unsafe { std::mem::zeroed() };
        r.version = struct_ver(4);
        r.resource_type = RESOURCE_DIRECTX;
        r.width = self.width;
        r.height = self.height;
        r.pitch = 0;
        r.resource_to_register = tex.as_raw();
        r.buffer_format = BUFFER_NV12;
        r.buffer_usage = INPUT_IMAGE;
        let st = call!(self.api, register_resource(self.enc, &mut r));
        if st != SUCCESS || r.registered_resource.is_null() {
            bail!(
                "NVIDIA's encoder didn't take the picture texture: {}",
                self.error(st)
            );
        }
        self.inputs.push((tex.clone(), r.registered_resource));
        Ok(self.inputs.len() - 1)
    }

    /// Encodes what is in input `input` now and returns the picture (the call
    /// waits for the card: a few milliseconds).
    pub fn encode(&mut self, input: usize, force_key: bool) -> anyhow::Result<Encoded> {
        let registered = self
            .inputs
            .get(input)
            .map(|(_, r)| *r)
            .ok_or_else(|| anyhow!("no such encoder input"))?;
        // SAFETY: zeroed plain data.
        let mut map: MapInputResource = unsafe { std::mem::zeroed() };
        map.version = struct_ver(4);
        map.registered_resource = registered;
        let st = call!(self.api, map_input_resource(self.enc, &mut map));
        if st != SUCCESS {
            bail!(
                "NVIDIA's encoder couldn't read the picture: {}",
                self.error(st)
            );
        }
        let result = self.encode_mapped(map.mapped_resource, map.mapped_buffer_fmt, force_key);
        let _ = call!(
            self.api,
            unmap_input_resource(self.enc, map.mapped_resource)
        );
        result
    }

    fn encode_mapped(
        &mut self,
        mapped: *mut c_void,
        fmt: u32,
        force_key: bool,
    ) -> anyhow::Result<Encoded> {
        // SAFETY: zeroed plain data.
        let mut pic: Box<PicParams> = Box::new(unsafe { std::mem::zeroed() });
        pic.version = struct_ver(6) | HI;
        pic.input_width = self.width;
        pic.input_height = self.height;
        pic.input_pitch = self.width;
        pic.encode_pic_flags = if force_key || self.n == 0 {
            PIC_FLAG_FORCEIDR | PIC_FLAG_OUTPUT_SPSPPS
        } else {
            0
        };
        pic.frame_idx = self.n as u32;
        pic.input_time_stamp = self.n;
        pic.input_buffer = mapped;
        pic.output_bitstream = self.bitstream;
        pic.buffer_fmt = fmt;
        pic.picture_struct = PIC_STRUCT_FRAME;
        self.n += 1;
        let st = call!(self.api, encode_picture(self.enc, &mut *pic));
        if st != SUCCESS {
            bail!(
                "NVIDIA's encoder didn't encode the picture: {}",
                self.error(st)
            );
        }
        // SAFETY: zeroed plain data.
        let mut lock: Box<LockBitstream> = Box::new(unsafe { std::mem::zeroed() });
        lock.version = struct_ver(1) | HI;
        lock.output_bitstream = self.bitstream;
        let st = call!(self.api, lock_bitstream(self.enc, &mut *lock));
        if st != SUCCESS {
            bail!("NVIDIA's encoder gave no picture back: {}", self.error(st));
        }
        // SAFETY: the driver says `bitstream_size_in_bytes` bytes are at the pointer
        // until the buffer is unlocked.
        let data = unsafe {
            std::slice::from_raw_parts(
                lock.bitstream_buffer_ptr as *const u8,
                lock.bitstream_size_in_bytes as usize,
            )
            .to_vec()
        };
        let key = lock.picture_type == PIC_TYPE_IDR || lock.picture_type == PIC_TYPE_I;
        let _ = call!(self.api, unlock_bitstream(self.enc, self.bitstream));
        anyhow::ensure!(!data.is_empty(), "NVIDIA's encoder gave an empty picture");
        Ok(Encoded { data, key })
    }

    /// Changes the bitrate while running (no key picture, no restart).
    pub fn set_bitrate(&mut self, bitrate: u32) {
        if bitrate == self.bitrate {
            return;
        }
        let before = self.config.rc_params;
        set_rate(&mut self.config.rc_params, bitrate, self.fps);
        // SAFETY: zeroed plain data.
        let mut r: Box<ReconfigureParams> = Box::new(unsafe { std::mem::zeroed() });
        r.version = struct_ver(1) | HI;
        r.re_init_encode_params = self.init;
        r.re_init_encode_params.encode_config = &mut *self.config;
        let st = call!(self.api, reconfigure_encoder(self.enc, &mut *r));
        if st == SUCCESS {
            self.bitrate = bitrate;
        } else {
            self.config.rc_params = before;
            tracing::debug!(
                "screen: NVIDIA's encoder kept its bitrate: {}",
                self.error(st)
            );
        }
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// The WebCodecs codec string: High profile at this size's level.
    pub fn codec_string(&self) -> String {
        format!("avc1.6400{:02X}", self.level_idc)
    }
}

/// Constant bitrate with a buffer of one picture: every picture fits its share of
/// the link, so none waits behind a big one.
fn set_rate(rc: &mut RcParams, bitrate: u32, fps: u32) {
    rc.version = struct_ver(1);
    rc.rate_control_mode = RC_CBR;
    rc.average_bit_rate = bitrate;
    rc.max_bit_rate = bitrate;
    rc.vbv_buffer_size = (bitrate / fps.max(1)).max(1);
    rc.vbv_initial_delay = rc.vbv_buffer_size;
    rc.multi_pass = TWO_PASS_QUARTER;
    rc.lookahead_depth = 0;
    rc.flags |= RC_FLAG_ZERO_REORDER_DELAY;
    rc.flags &= !(RC_FLAG_LOOKAHEAD | RC_FLAG_AQ | RC_FLAG_TEMPORAL_AQ | RC_FLAG_NON_REF_P);
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        for (_, r) in self.inputs.drain(..) {
            let _ = call!(self.api, unregister_resource(self.enc, r));
        }
        if !self.bitstream.is_null() {
            let _ = call!(self.api, destroy_bitstream_buffer(self.enc, self.bitstream));
        }
        let _ = call!(self.api, destroy_encoder(self.enc));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_the_headers() {
        // NVENCAPI_VERSION and two structure versions as the header's macros give them.
        assert_eq!(API_VERSION, 0x0100_000c);
        assert_eq!(struct_ver(2), 0x7102_000c);
        assert_eq!(struct_ver(8) | HI, 0xf108_000c);
    }

    #[test]
    fn one_picture_buffer() {
        // SAFETY: zeroed plain data.
        let mut rc: RcParams = unsafe { std::mem::zeroed() };
        rc.flags = RC_FLAG_LOOKAHEAD | RC_FLAG_AQ;
        set_rate(&mut rc, 12_000_000, 60);
        assert_eq!(rc.rate_control_mode, RC_CBR);
        assert_eq!(rc.vbv_buffer_size, 200_000);
        assert_eq!(rc.flags, RC_FLAG_ZERO_REORDER_DELAY);
    }
}
