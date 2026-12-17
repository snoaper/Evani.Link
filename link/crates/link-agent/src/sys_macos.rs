//! The few CoreFoundation and IOKit calls the agent needs on macOS (power notices
//! and keep-awake). Declared by hand from Apple's public headers; no code copied.

#![allow(non_upper_case_globals, non_camel_case_types, dead_code)]

use std::ffi::c_void;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFAllocatorRef = *const c_void;
pub type CFRunLoopRef = *mut c_void;
pub type CFRunLoopSourceRef = *mut c_void;
pub type CFIndex = isize;
pub type Boolean = u8;
pub type CFStringEncoding = u32;
pub type IOReturn = i32;
pub type io_object_t = u32;
pub type io_connect_t = u32;
pub type io_service_t = u32;
pub type IONotificationPortRef = *mut c_void;
pub type IOPMAssertionID = u32;
pub type IOServiceInterestCallback = unsafe extern "C" fn(
    refcon: *mut c_void,
    service: io_service_t,
    message_type: u32,
    message_argument: *mut c_void,
);

pub const kCFStringEncodingUTF8: CFStringEncoding = 0x0800_0100;
pub const kIOPMAssertionLevelOn: u32 = 255;

// iokit_common_msg(x) = sys_iokit (0xE0000000) | sub_iokit_common (0) | x
pub const IO_MESSAGE_CAN_SYSTEM_SLEEP: u32 = 0xE000_0270;
pub const IO_MESSAGE_SYSTEM_WILL_SLEEP: u32 = 0xE000_0280;
pub const IO_MESSAGE_SYSTEM_WILL_NOT_SLEEP: u32 = 0xE000_0290;
pub const IO_MESSAGE_SYSTEM_HAS_POWERED_ON: u32 = 0xE000_0300;
pub const IO_MESSAGE_SYSTEM_WILL_POWER_ON: u32 = 0xE000_0320;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub static kCFRunLoopDefaultMode: CFStringRef;
    pub fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: CFStringEncoding,
        is_external_representation: Boolean,
    ) -> CFStringRef;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    pub fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    pub fn CFRunLoopRunInMode(
        mode: CFStringRef,
        seconds: f64,
        return_after_source_handled: Boolean,
    ) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    pub fn IORegisterForSystemPower(
        refcon: *mut c_void,
        the_port_ref: *mut IONotificationPortRef,
        callback: IOServiceInterestCallback,
        notifier: *mut io_object_t,
    ) -> io_connect_t;
    pub fn IODeregisterForSystemPower(notifier: *mut io_object_t) -> IOReturn;
    pub fn IOAllowPowerChange(kernel_port: io_connect_t, notification_id: isize) -> IOReturn;
    pub fn IONotificationPortGetRunLoopSource(notify: IONotificationPortRef) -> CFRunLoopSourceRef;
    pub fn IONotificationPortDestroy(notify: IONotificationPortRef);
    pub fn IOServiceClose(connect: io_connect_t) -> IOReturn;
    pub fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        level: u32,
        assertion_name: CFStringRef,
        assertion_id: *mut IOPMAssertionID,
    ) -> IOReturn;
    pub fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
}

/// An owned CFString, released on drop.
pub struct CfString(CFStringRef);

impl CfString {
    /// Makes a CFString from UTF-8 text, or `None` if CoreFoundation refuses it.
    pub fn new(s: &str) -> Option<Self> {
        let len = CFIndex::try_from(s.len()).ok()?;
        // SAFETY: `s` is valid UTF-8 of `len` bytes; the result is owned by CfString.
        let r = unsafe {
            CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), len, kCFStringEncodingUTF8, 0)
        };
        if r.is_null() { None } else { Some(CfString(r)) }
    }

    pub fn get(&self) -> CFStringRef {
        self.0
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY: we own one reference, made by CFStringCreateWithBytes.
        unsafe { CFRelease(self.0) }
    }
}
