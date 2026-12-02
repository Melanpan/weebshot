//! Which GPU WebGPU would use, asked of Dawn directly through the standard `webgpu.h` C API
//! (ONNX Runtime doesn't expose its adapter). Software adapters, such as WARP on Windows or
//! lavapipe/SwiftShader on Linux, run models many times slower than ONNX Runtime's own CPU
//! backend, so `auto` must not pick them.

use std::{
    ffi::{CStr, c_char, c_void},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Discrete,
    Integrated,
    /// A software rasterizer: slower than the CPU backend.
    Software,
    Unknown,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Discrete => "discrete",
            Kind::Integrated => "integrated",
            Kind::Software => "software",
            Kind::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub name: String,
    pub kind: Kind,
}

// `webgpu.h` (webgpu-headers 1.0, which Dawn implements). Only plain types cross the
// boundary: `options` is passed as NULL, so no descriptor layouts are involved.
#[repr(C)]
#[derive(Clone, Copy)]
struct StringView {
    data: *const c_char,
    length: usize,
}

const STRLEN: usize = usize::MAX;
const CALLBACK_MODE_ALLOW_PROCESS_EVENTS: u32 = 2;
const REQUEST_ADAPTER_STATUS_SUCCESS: u32 = 1;
const STATUS_SUCCESS: u32 = 1;
/// Microsoft Basic Render Driver (WARP), Windows' software Direct3D 12 renderer.
const WARP: (u32, u32) = (0x1414, 0x8c);

type RequestAdapterCallback =
    unsafe extern "C" fn(u32, *mut c_void, StringView, *mut c_void, *mut c_void);

#[repr(C)]
struct RequestAdapterCallbackInfo {
    next_in_chain: *const c_void,
    mode: u32,
    callback: RequestAdapterCallback,
    userdata1: *mut c_void,
    userdata2: *mut c_void,
}

#[repr(C)]
struct Future {
    id: u64,
}

#[repr(C)]
struct AdapterInfo {
    next_in_chain: *mut c_void,
    vendor: StringView,
    architecture: StringView,
    device: StringView,
    description: StringView,
    backend_type: u32,
    adapter_type: u32,
    vendor_id: u32,
    device_id: u32,
    /// Room for fields newer headers append (subgroup sizes, …).
    _reserved: [u64; 8],
}

// Linked through `ort`, which links Dawn for its WebGPU execution provider.
unsafe extern "C" {
    fn wgpuCreateInstance(descriptor: *const c_void) -> *mut c_void;
    fn wgpuInstanceRequestAdapter(
        instance: *mut c_void,
        options: *const c_void,
        callback_info: RequestAdapterCallbackInfo,
    ) -> Future;
    fn wgpuInstanceProcessEvents(instance: *mut c_void);
    fn wgpuAdapterGetInfo(adapter: *mut c_void, info: *mut AdapterInfo) -> u32;
    fn wgpuAdapterRelease(adapter: *mut c_void);
    fn wgpuInstanceRelease(instance: *mut c_void);
}

/// Set by the callback: `Some(adapter)` once Dawn answered (a null adapter means none).
struct Reply(Option<*mut c_void>);

unsafe extern "C" fn on_adapter(
    status: u32,
    adapter: *mut c_void,
    _message: StringView,
    userdata1: *mut c_void,
    _userdata2: *mut c_void,
) {
    // SAFETY: userdata1 is the `Reply` that `default_adapter` keeps alive until answered.
    let reply = unsafe { &mut *userdata1.cast::<Reply>() };
    let ok = status == REQUEST_ADAPTER_STATUS_SUCCESS && !adapter.is_null();
    reply.0 = Some(if ok { adapter } else { std::ptr::null_mut() });
}

fn string(view: StringView) -> String {
    if view.data.is_null() {
        return String::new();
    }
    // SAFETY: Dawn's views point at memory owned by the AdapterInfo, valid until it is freed
    // (it never is here: the strings are tiny and this runs once).
    unsafe {
        if view.length == STRLEN {
            CStr::from_ptr(view.data).to_string_lossy().into_owned()
        } else {
            let bytes = std::slice::from_raw_parts(view.data.cast::<u8>(), view.length);
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

/// The adapter Dawn picks by default, or `None` if there is no WebGPU adapter at all.
pub fn default_adapter() -> Option<Adapter> {
    // SAFETY: plain webgpu.h calls; `reply` outlives every callback because we wait for it
    // (or leak it on timeout, so a late callback still writes to valid memory).
    unsafe {
        let instance = wgpuCreateInstance(std::ptr::null());
        if instance.is_null() {
            return None;
        }
        let reply = Box::into_raw(Box::new(Reply(None)));
        wgpuInstanceRequestAdapter(
            instance,
            std::ptr::null(),
            RequestAdapterCallbackInfo {
                next_in_chain: std::ptr::null(),
                mode: CALLBACK_MODE_ALLOW_PROCESS_EVENTS,
                callback: on_adapter,
                userdata1: reply.cast(),
                userdata2: std::ptr::null_mut(),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while (*reply).0.is_none() {
            if Instant::now() > deadline {
                // Leak `reply` and the instance: a callback may still arrive.
                return None;
            }
            wgpuInstanceProcessEvents(instance);
            std::thread::sleep(Duration::from_millis(1));
        }
        let adapter = Box::from_raw(reply).0.unwrap_or(std::ptr::null_mut());
        let result = if adapter.is_null() {
            None
        } else {
            let mut info: AdapterInfo = std::mem::zeroed();
            let result = (wgpuAdapterGetInfo(adapter, &mut info) == STATUS_SUCCESS).then(|| {
                let kind = match info.adapter_type {
                    // Dawn's D3D12 backend calls WARP integrated: recognise it by its ids.
                    _ if (info.vendor_id, info.device_id) == WARP => Kind::Software,
                    1 => Kind::Discrete,
                    2 => Kind::Integrated,
                    3 => Kind::Software,
                    _ => Kind::Unknown,
                };
                let mut name = string(info.device);
                if name.is_empty() {
                    name = string(info.description);
                }
                Adapter { name, kind }
            });
            wgpuAdapterRelease(adapter);
            result
        };
        wgpuInstanceRelease(instance);
        result
    }
}
