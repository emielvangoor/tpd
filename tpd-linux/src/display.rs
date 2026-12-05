//! The display backend: libkrun's virtio-gpu scanout drawn into the display protocol's surfaces.
//!
//! Every method runs on libkrun's GPU worker thread. Each present takes a surface the client owns
//! (waiting until the server hands one back), copies the scanout into it and gives it to the
//! server with `Client::frame`. The guest reuses a scanout's memory as soon as the flush that
//! presented it completes, so a present returns only once the GPU has finished the copy.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};

use anyhow::{Context, Result};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLTexture,
    MTLTextureDescriptor,
};
use tpd_display::{Client, SURFACES};

use crate::krun::{self, DisplayBackend, DisplayVtable, Rect};

/// Which of the protocol's surfaces the client may draw into: all of them when it connects, then
/// each one from `Client::frame` until the server `release`s it.
pub struct Ownership {
    owned: Mutex<[bool; SURFACES]>,
    returned: Condvar,
}

impl Ownership {
    pub fn new() -> Self {
        Self {
            owned: Mutex::new([true; SURFACES]),
            returned: Condvar::new(),
        }
    }

    /// The server no longer shows `surface`: it is the client's again.
    pub fn release(&self, surface: usize) {
        self.owned.lock().expect("surface ownership lock")[surface] = true;
        // Only the GPU worker waits.
        self.returned.notify_one();
    }

    /// Takes a surface the client owns, waiting for the server to hand one back if it holds all.
    pub fn acquire(&self) -> usize {
        let mut owned = self
            .returned
            .wait_while(self.owned.lock().expect("surface ownership lock"), |owned| {
                !owned.contains(&true)
            })
            .expect("surface ownership lock");
        let surface = owned.iter().position(|&owned| owned).expect("the wait left one owned");
        owned[surface] = false;
        surface
    }
}

/// What `create` turns into the display: the connection and one texture over each surface, made
/// once because Metal textures over IOSurfaces are expensive to make per frame.
struct Setup {
    client: Client,
    ownership: Arc<Ownership>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    targets: Vec<Retained<ProtocolObject<dyn MTLTexture>>>,
    width: usize,
    height: usize,
}

/// The backend that draws into `surfaces` (the display's, `width`x`height` BGRA) and hands them
/// to the server through `client`. `ownership` is told by the caller which surfaces come back.
pub fn backend(
    client: Client,
    surfaces: &[CFRetained<IOSurfaceRef>],
    ownership: Arc<Ownership>,
    width: u32,
    height: u32,
) -> Result<DisplayBackend> {
    let device = MTLCreateSystemDefaultDevice().context("no Metal device")?;
    let queue = device.newCommandQueue().context("no Metal command queue")?;
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,
            width as usize,
            height as usize,
            false,
        )
    };
    let targets = surfaces
        .iter()
        .map(|surface| {
            device
                .newTextureWithDescriptor_iosurface_plane(&descriptor, surface, 0)
                .context("newTextureWithDescriptor:iosurface: failed")
        })
        .collect::<Result<Vec<_>>>()?;
    let setup = Box::new(Setup {
        client,
        ownership,
        queue,
        targets,
        width: width as usize,
        height: height as usize,
    });
    Ok(DisplayBackend {
        features: krun::DISPLAY_FEATURE_BASIC_FRAMEBUFFER | krun::DISPLAY_FEATURE_METAL_TEXTURE,
        create_userdata: Box::into_raw(setup).cast(),
        create: Some(create),
        vtable: DisplayVtable {
            destroy: Some(destroy),
            disable_scanout: Some(disable_scanout),
            configure_scanout: Some(configure_scanout),
            alloc_frame: Some(alloc_frame),
            present_frame: Some(present_frame),
            present_texture: Some(present_texture),
        },
    })
}

/// A scanout as the guest configured it.
struct Scanout {
    width: usize,
    height: usize,
    format: u32,
    /// The guest's CPU-drawn frame (the console before the compositor starts), once it asks for one.
    frame: Option<Vec<u8>>,
}

struct Display {
    setup: Setup,
    /// The only scanout: the one display we add.
    scanout: Option<Scanout>,
}

/// The display's one scanout id.
const SCANOUT: u32 = 0;

/// The bytes per pixel of every format we take.
const BYTES_PER_PIXEL: usize = 4;

/// libkrun's `create_userdata` is the `Setup` box `backend` made.
unsafe extern "C" fn create(instance: *mut *mut c_void, userdata: *const c_void, _: *const c_void) -> i32 {
    // SAFETY: `backend` passed the pointer from Box::into_raw, once.
    let setup = *unsafe { Box::from_raw(userdata.cast_mut().cast::<Setup>()) };
    let display = Box::new(Display { setup, scanout: None });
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

/// The surface a frame goes into may hold any earlier frame, so the whole frame is copied and
/// `_damage` is of no use.
unsafe extern "C" fn present_frame(instance: *mut c_void, scanout_id: u32, frame_id: u32, _damage: *const Rect) -> i32 {
    status(display(instance).present_frame(scanout_id, frame_id).map(|()| 0))
}

/// The scanout's contents are the whole texture; `_damage` is of no use for the same reason.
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
        self.scanout = Some(Scanout {
            width: width as usize,
            height: height as usize,
            format,
            frame: None,
        });
        Ok(())
    }

    fn alloc_frame(&mut self, scanout_id: u32) -> Result<(u32, &mut [u8]), i32> {
        let scanout = self.scanout(scanout_id)?;
        // Of the guest's formats only the BGRA byte orders are the surfaces', and nothing here
        // swizzles.
        if !matches!(
            scanout.format,
            krun::DISPLAY_FORMAT_B8G8R8A8_UNORM | krun::DISPLAY_FORMAT_B8G8R8X8_UNORM
        ) {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        // One frame is all the guest needs: presenting copies it out before returning, so it is
        // free again at once.
        let (width, height) = (scanout.width, scanout.height);
        let pixels = scanout
            .frame
            .get_or_insert_with(|| vec![0; width * height * BYTES_PER_PIXEL]);
        Ok((0, pixels.as_mut_slice()))
    }

    fn present_frame(&mut self, scanout_id: u32, frame_id: u32) -> Result<(), i32> {
        let (width, height) = (self.setup.width, self.setup.height);
        let scanout = self.scanout(scanout_id)?;
        if (scanout.width, scanout.height) != (width, height) {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        let pixels = scanout
            .frame
            .as_ref()
            .filter(|_| frame_id == 0)
            .ok_or(krun::DISPLAY_ERR_INVALID_PARAM)?;
        let pixels = NonNull::from(pixels.as_slice()).cast();
        self.setup.draw(|target| {
            let region = MTLRegion {
                origin: MTLOrigin { x: 0, y: 0, z: 0 },
                size: MTLSize {
                    width,
                    height,
                    depth: 1,
                },
            };
            // SAFETY: the region is the whole texture and the frame holds `height` rows of
            // `width` pixels.
            unsafe {
                target.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, pixels, width * BYTES_PER_PIXEL)
            };
            Ok(())
        })
    }

    fn present_texture(&mut self, scanout_id: u32, texture: &ProtocolObject<dyn MTLTexture>) -> Result<(), i32> {
        self.scanout(scanout_id)?;
        // Checked before waiting for a surface: it must be the surfaces' size and format.
        if (texture.width(), texture.height(), texture.pixelFormat())
            != (self.setup.width, self.setup.height, MTLPixelFormat::BGRA8Unorm)
        {
            return Err(krun::DISPLAY_ERR_INVALID_PARAM);
        }
        let queue = self.setup.queue.clone();
        self.setup.draw(|target| {
            // This thread has no autorelease pool of its own.
            autoreleasepool(|_| {
                let commands = queue.commandBuffer().ok_or(krun::DISPLAY_ERR_INTERNAL)?;
                let blit = commands.blitCommandEncoder().ok_or(krun::DISPLAY_ERR_INTERNAL)?;
                // SAFETY: both textures are 2D, one slice and one level, of the same size and format.
                unsafe { blit.copyFromTexture_toTexture(texture, target) };
                blit.endEncoding();
                commands.commit();
                commands.waitUntilCompleted();
                if commands.status() == MTLCommandBufferStatus::Error {
                    return Err(krun::DISPLAY_ERR_INTERNAL);
                }
                Ok(())
            })
        })
    }
}

impl Setup {
    /// Has `draw` fill a surface the client owns, waiting for one if the server holds them all,
    /// and hands it to the server; a surface `draw` failed on is the client's again.
    fn draw(&self, draw: impl FnOnce(&ProtocolObject<dyn MTLTexture>) -> Result<(), i32>) -> Result<(), i32> {
        let surface = self.ownership.acquire();
        match draw(&self.targets[surface]) {
            Ok(()) => {
                self.client.frame(surface);
                Ok(())
            }
            Err(error) => {
                self.ownership.release(surface);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn all_surfaces_are_the_clients_at_first_and_each_is_taken_once() {
        let ownership = Ownership::new();
        let mut taken: Vec<_> = (0..SURFACES).map(|_| ownership.acquire()).collect();
        taken.sort();
        assert_eq!(taken, (0..SURFACES).collect::<Vec<_>>());
    }

    #[test]
    fn acquire_waits_for_the_server_to_release_a_surface() {
        let ownership = Arc::new(Ownership::new());
        (0..SURFACES).for_each(|_| _ = ownership.acquire());
        let (tx, rx) = mpsc::channel();
        let waiter = {
            let ownership = ownership.clone();
            std::thread::spawn(move || tx.send(ownership.acquire()).unwrap())
        };
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "every surface is the server's"
        );
        ownership.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(1));
        waiter.join().unwrap();
    }

    #[test]
    fn a_released_surface_is_taken_again_only_after_the_next_release() {
        let ownership = Ownership::new();
        (0..SURFACES).for_each(|_| _ = ownership.acquire());
        ownership.release(2);
        assert_eq!(ownership.acquire(), 2);
        ownership.release(0);
        ownership.release(2);
        let mut taken = [ownership.acquire(), ownership.acquire()];
        taken.sort();
        assert_eq!(taken, [0, 2]);
    }
}
