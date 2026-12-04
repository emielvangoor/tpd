//! The display through the private IOMobileFramebuffer framework (docs/probes/p1-iomfb.md).
//!
//! Opens the first `IOMobileFramebuffer` IOKit service directly: `IOMobileFramebufferGetMainDisplay`
//! skips displays flagged external, and the VM's `AppleParavirtDisplay` is one. Swaps do not block
//! (docs/probes/p2-metal.md); pacing is the caller's job.

use std::ffi::{CStr, c_char, c_void};

use anyhow::{Context, Result, bail, ensure};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
use objc2_io_surface::{
    IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow, kIOSurfaceHeight, kIOSurfacePixelFormat,
    kIOSurfaceWidth,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Default)]
struct CGSize {
    width: f64,
    height: f64,
}

type Handle = *mut c_void;

// Signatures confirmed from the argument registers each exported trampoline leaves untouched.
type OpenFn = unsafe extern "C" fn(service: u32, task: u32, kind: u32, out: *mut Handle) -> i32;
type GetDisplaySizeFn = unsafe extern "C" fn(Handle, *mut CGSize) -> i32;
type SwapBeginFn = unsafe extern "C" fn(Handle, *mut i32) -> i32;
type SwapSetLayerFn = unsafe extern "C" fn(Handle, i32, *const IOSurfaceRef, CGRect, CGRect, i32) -> i32;
type SwapEndFn = unsafe extern "C" fn(Handle) -> i32;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
    fn IOObjectGetClass(object: u32, class_name: *mut c_char) -> i32;
    fn IOObjectRelease(object: u32) -> i32;
}

const BGRA: i32 = 0x4247_5241; // 'BGRA'

pub struct Framebuffer {
    handle: Handle,
    swap_begin: SwapBeginFn,
    swap_set_layer: SwapSetLayerFn,
    swap_end: SwapEndFn,
    pub service_class: String,
    pub width: usize,
    pub height: usize,
}

fn check(what: &str, kr: i32) -> Result<()> {
    ensure!(kr == 0, "{what}: {:#010x}", kr as u32);
    Ok(())
}

unsafe fn symbol<T>(library: *mut c_void, name: &CStr) -> Result<T> {
    let address = unsafe { libc::dlsym(library, name.as_ptr()) };
    ensure!(!address.is_null(), "dlsym {}: missing", name.to_string_lossy());
    Ok(unsafe { std::mem::transmute_copy(&address) })
}

impl Framebuffer {
    pub fn open() -> Result<Self> {
        let path = c"/System/Library/PrivateFrameworks/IOMobileFramebuffer.framework/IOMobileFramebuffer";
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
        if library.is_null() {
            bail!(
                "dlopen IOMobileFramebuffer: {}",
                unsafe { CStr::from_ptr(libc::dlerror()) }.to_string_lossy()
            );
        }
        let (open, get_display_size, swap_begin, swap_set_layer, swap_end) = unsafe {
            (
                symbol::<OpenFn>(library, c"IOMobileFramebufferOpen")?,
                symbol::<GetDisplaySizeFn>(library, c"IOMobileFramebufferGetDisplaySize")?,
                symbol::<SwapBeginFn>(library, c"IOMobileFramebufferSwapBegin")?,
                symbol::<SwapSetLayerFn>(library, c"IOMobileFramebufferSwapSetLayer")?,
                symbol::<SwapEndFn>(library, c"IOMobileFramebufferSwapEnd")?,
            )
        };

        // IOServiceGetMatchingService consumes the matching dictionary.
        let service = unsafe { IOServiceGetMatchingService(0, IOServiceMatching(c"IOMobileFramebuffer".as_ptr())) };
        ensure!(service != 0, "no IOMobileFramebuffer service");
        let mut class_name = [0 as c_char; 128];
        unsafe { IOObjectGetClass(service, class_name.as_mut_ptr()) };
        let service_class = unsafe { CStr::from_ptr(class_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        let mut handle: Handle = std::ptr::null_mut();
        #[allow(deprecated)]
        let task = unsafe { libc::mach_task_self() };
        let opened = unsafe { open(service, task, 0, &mut handle) };
        unsafe { IOObjectRelease(service) };
        check("IOMobileFramebufferOpen", opened)?;
        ensure!(!handle.is_null(), "IOMobileFramebufferOpen returned no framebuffer");

        let mut size = CGSize::default();
        check("IOMobileFramebufferGetDisplaySize", unsafe {
            get_display_size(handle, &mut size)
        })?;
        Ok(Self {
            handle,
            swap_begin,
            swap_set_layer,
            swap_end,
            service_class,
            width: size.width as usize,
            height: size.height as usize,
        })
    }

    /// A display-sized BGRA surface: a swap source and a Metal render target.
    pub fn make_surface(&self) -> Result<CFRetained<IOSurfaceRef>> {
        let bytes_per_row = (self.width * 4 + 63) & !63;
        let keys: [&CFString; 5] = unsafe {
            [
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfaceBytesPerRow,
                kIOSurfacePixelFormat,
            ]
        };
        let values = [
            CFNumber::new_i64(self.width as i64),
            CFNumber::new_i64(self.height as i64),
            CFNumber::new_i32(4),
            CFNumber::new_i64(bytes_per_row as i64),
            CFNumber::new_i32(BGRA),
        ];
        let values: Vec<&CFNumber> = values.iter().map(|v| &**v).collect();
        let properties = CFDictionary::from_slices(&keys, &values);
        unsafe { IOSurfaceRef::new(properties.as_opaque()) }.context("IOSurfaceCreate failed")
    }

    /// Puts `surface` full-screen on layer 0.
    pub fn present(&self, surface: &IOSurfaceRef) -> Result<()> {
        let rect = CGRect {
            x: 0.0,
            y: 0.0,
            width: self.width as f64,
            height: self.height as f64,
        };
        let mut token = 0;
        unsafe {
            check("SwapBegin", (self.swap_begin)(self.handle, &mut token))?;
            check(
                "SwapSetLayer",
                (self.swap_set_layer)(self.handle, 0, surface, rect, rect, 0),
            )?;
            check("SwapEnd", (self.swap_end)(self.handle))
        }
    }
}
