//! The display backend: libkrun's virtio-gpu scanout shown through a CAMetalLayer.
//!
//! Every method runs on libkrun's GPU worker thread, which is not the main thread that owns the
//! layer's window; CAMetalLayer hands out drawables from any thread. The guest reuses a scanout's
//! memory as soon as the flush that presented it completes, so each present blocks until the GPU
//! has copied the scanout into the drawable.

use std::ffi::c_void;
use std::ptr::NonNull;

use anyhow::{Context, Result};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSSize;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLTexture,
    MTLTextureDescriptor,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer, CATransaction};

use crate::krun::{self, DisplayBackend, DisplayVtable, Rect};

/// The layer the scanout is drawn into (for the caller to host in a view), and the backend that
/// draws into it. The backend owns a reference to the layer until libkrun creates the display.
pub fn new() -> Result<(Retained<CAMetalLayer>, DisplayBackend)> {
    let device = MTLCreateSystemDefaultDevice().context("no Metal device")?;
    let layer = CAMetalLayer::new();
    layer.setDevice(Some(&device));
    layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    // Drawables are written by blits, which a framebuffer-only texture does not allow.
    layer.setFramebufferOnly(false);
    // The guest's scanouts are opaque desktops; the X8 formats leave their alpha undefined.
    layer.setOpaque(true);
    let backend = DisplayBackend {
        features: krun::DISPLAY_FEATURE_BASIC_FRAMEBUFFER | krun::DISPLAY_FEATURE_METAL_TEXTURE,
        create_userdata: Retained::into_raw(layer.clone()).cast(),
        create: Some(create),
        vtable: DisplayVtable {
            destroy: Some(destroy),
            disable_scanout: Some(disable_scanout),
            configure_scanout: Some(configure_scanout),
            alloc_frame: Some(alloc_frame),
            present_frame: Some(present_frame),
            present_texture: Some(present_texture),
        },
    };
    Ok((layer, backend))
}

/// A scanout as the guest configured it.
struct Scanout {
    width: usize,
    height: usize,
    format: u32,
    /// The guest's CPU-drawn frame (the console before the compositor starts), once it asks for one.
    frame: Option<Frame>,
}

/// CPU frames are uploaded into a texture that outlives them, so a present only copies what changed.
struct Frame {
    pixels: Vec<u8>,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

struct Display {
    layer: Retained<CAMetalLayer>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    /// The only scanout: the one display we add.
    scanout: Option<Scanout>,
}

/// The display's one scanout id.
const SCANOUT: u32 = 0;

/// The bytes per pixel of every format we take.
const BYTES_PER_PIXEL: usize = 4;

/// libkrun's `create_userdata` is the +1 layer reference `new` made.
unsafe extern "C" fn create(instance: *mut *mut c_void, userdata: *const c_void, _: *const c_void) -> i32 {
    // SAFETY: `new` passed the pointer from Retained::into_raw, once.
    let layer = unsafe { Retained::from_raw(userdata.cast_mut().cast::<CAMetalLayer>()) }.expect("the layer");
    let Some(queue) = layer.device().and_then(|device| device.newCommandQueue()) else {
        return krun::DISPLAY_ERR_INTERNAL;
    };
    let display = Box::new(Display {
        layer,
        queue,
        scanout: None,
    });
    unsafe { *instance = Box::into_raw(display).cast() };
    0
}

unsafe extern "C" fn destroy(instance: *mut c_void) -> i32 {
    // SAFETY: `instance` is the box `create` made.
    drop(unsafe { Box::from_raw(instance.cast::<Display>()) });
    0
}

/// SAFETY of the callbacks: `instance` is the box `create` made, used by the GPU worker thread only.
fn display<'a>(instance: *mut c_void) -> &'a mut Display {
    unsafe { &mut *instance.cast::<Display>() }
}

/// Turns a callback's result into libkrun's convention: a non-negative value or a negative error.
fn status(result: Result<i32, i32>) -> i32 {
    result.unwrap_or_else(|error| error)
}

unsafe extern "C" fn disable_scanout(instance: *mut c_void, scanout_id: u32) -> i32 {
    status(display(instance).disable_scanout(scanout_id).map(|()| 0))
}

unsafe extern "C" fn configure_scanout(
    instance: *mut c_void,
    scanout_id: u32,
    _display_width: u32,
    _display_height: u32,
    width: u32,
    height: u32,
    format: u32,
) -> i32 {
    status(
        display(instance)
            .configure_scanout(scanout_id, width, height, format)
            .map(|()| 0),
    )
}

unsafe extern "C" fn alloc_frame(
    instance: *mut c_void,
    scanout_id: u32,
    buffer: *mut *mut u8,
    buffer_size: *mut usize,
) -> i32 {
    status(display(instance).alloc_frame(scanout_id).map(|(frame_id, pixels)| {
        unsafe {
            *buffer = pixels.as_mut_ptr();
            *buffer_size = pixels.len();
        }
        frame_id as i32
    }))
}

unsafe extern "C" fn present_frame(instance: *mut c_void, scanout_id: u32, frame_id: u32, damage: *const Rect) -> i32 {
    status(
        display(instance)
            .present_frame(scanout_id, frame_id, unsafe { damage.as_ref() })
            .map(|()| 0),
    )
}

/// The scanout's contents are the whole texture; `_damage` could narrow the copy, but the drawable
/// is a fresh surface that needs all of it anyway.
unsafe extern "C" fn present_texture(
    instance: *mut c_void,
    scanout_id: u32,
    texture: *mut c_void,
    _damage: *const Rect,
) -> i32 {
    // SAFETY: libkrun passes a live `id<MTLTexture>` it keeps until we return.
    let texture = unsafe { &*texture.cast::<ProtocolObject<dyn MTLTexture>>() };
    status(display(instance).present_texture(scanout_id, texture).map(|()| 0))
}

impl Display {
    fn scanout(&mut self, scanout_id: u32) -> Result<&mut Scanout, i32> {
        if scanout_id != SCANOUT {
            return Err(krun::DISPLAY_ERR_INVALID_SCANOUT_ID);
        }
        self.scanout.as_mut().ok_or(krun::DISPLAY_ERR_INVALID_SCANOUT_ID)
    }

    fn disable_scanout(&mut self, scanout_id: u32) -> Result<(), i32> {
        self.scanout(scanout_id)?;
        self.scanout = None;
        Ok(())
    }

    fn configure_scanout(&mut self, scanout_id: u32, width: u32, height: u32, format: u32) -> Result<(), i32> {
        if scanout_id != SCANOUT {
            return Err(krun::DISPLAY_ERR_INVALID_SCANOUT_ID);
        }
        if width == 0 || height == 0 {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        // This thread runs no run loop to commit the implicit transaction a layer change opens.
        CATransaction::begin();
        self.layer.setDrawableSize(NSSize::new(width as f64, height as f64));
        CATransaction::commit();
        self.scanout = Some(Scanout {
            width: width as usize,
            height: height as usize,
            format,
            frame: None,
        });
        Ok(())
    }

    fn alloc_frame(&mut self, scanout_id: u32) -> Result<(u32, &mut [u8]), i32> {
        let device = self.layer.device().ok_or(krun::DISPLAY_ERR_INTERNAL)?;
        let scanout = self.scanout(scanout_id)?;
        // Of the guest's formats only the BGRA byte orders are the drawable's, and the blit that
        // presents a frame does not swizzle.
        if !matches!(
            scanout.format,
            krun::DISPLAY_FORMAT_B8G8R8A8_UNORM | krun::DISPLAY_FORMAT_B8G8R8X8_UNORM
        ) {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        if scanout.frame.is_none() {
            let descriptor = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    MTLPixelFormat::BGRA8Unorm,
                    scanout.width,
                    scanout.height,
                    false,
                )
            };
            let texture = device
                .newTextureWithDescriptor(&descriptor)
                .ok_or(krun::DISPLAY_ERR_INTERNAL)?;
            let pixels = vec![0; scanout.width * scanout.height * BYTES_PER_PIXEL];
            scanout.frame = Some(Frame { pixels, texture });
        }
        // One frame is all the guest needs: presenting copies it out before returning, so it is
        // free again at once.
        let frame = scanout.frame.as_mut().expect("just made");
        Ok((0, &mut frame.pixels))
    }

    fn present_frame(&mut self, scanout_id: u32, frame_id: u32, damage: Option<&Rect>) -> Result<(), i32> {
        let (layer, queue) = (self.layer.clone(), self.queue.clone());
        let scanout = self.scanout(scanout_id)?;
        let (width, height) = (scanout.width, scanout.height);
        let frame = scanout
            .frame
            .as_ref()
            .filter(|_| frame_id == 0)
            .ok_or(krun::DISPLAY_ERR_INVALID_PARAM)?;
        let whole = Rect {
            x: 0,
            y: 0,
            width: width as u32,
            height: height as u32,
        };
        let damage = damage.unwrap_or(&whole);
        let (x, y, w, h) = (
            damage.x as usize,
            damage.y as usize,
            damage.width as usize,
            damage.height as usize,
        );
        if x + w > width || y + h > height {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        let stride = width * BYTES_PER_PIXEL;
        let region = MTLRegion {
            origin: MTLOrigin { x, y, z: 0 },
            size: MTLSize {
                width: w,
                height: h,
                depth: 1,
            },
        };
        let first_pixel = NonNull::from(&frame.pixels[y * stride + x * BYTES_PER_PIXEL..]).cast();
        // SAFETY: the region lies inside the texture and the buffer holds `h` rows of `stride`
        // bytes from its first pixel on.
        unsafe {
            frame
                .texture
                .replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, first_pixel, stride)
        };
        present(&layer, &queue, &frame.texture)
    }

    fn present_texture(&mut self, scanout_id: u32, texture: &ProtocolObject<dyn MTLTexture>) -> Result<(), i32> {
        self.scanout(scanout_id)?;
        present(&self.layer, &self.queue, texture)
    }
}

/// Copies `source` into the layer's next drawable and presents it, returning once the GPU is done
/// with `source`. Fails if `source` is not the drawable's size and format (the configured scanout's).
fn present(
    layer: &CAMetalLayer,
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    source: &ProtocolObject<dyn MTLTexture>,
) -> Result<(), i32> {
    // This thread has no autorelease pool of its own.
    autoreleasepool(|_| {
        let drawable = layer.nextDrawable().ok_or(krun::DISPLAY_ERR_INTERNAL)?;
        let target = drawable.texture();
        if (source.width(), source.height(), source.pixelFormat())
            != (target.width(), target.height(), target.pixelFormat())
        {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        let commands = queue.commandBuffer().ok_or(krun::DISPLAY_ERR_INTERNAL)?;
        let blit = commands.blitCommandEncoder().ok_or(krun::DISPLAY_ERR_INTERNAL)?;
        // SAFETY: both textures are 2D, one slice and one level, of the same size and format.
        unsafe { blit.copyFromTexture_toTexture(source, &target) };
        blit.endEncoding();
        commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
        commands.commit();
        commands.waitUntilCompleted();
        if commands.status() == MTLCommandBufferStatus::Error {
            return Err(krun::DISPLAY_ERR_INTERNAL);
        }
        Ok(())
    })
}
