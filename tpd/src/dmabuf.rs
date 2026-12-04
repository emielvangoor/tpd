//! Linux DMABUFs (zwp_linux_dmabuf_v1). Clients that render on the GPU in the Linux VM hand over
//! DMABUFs; waypipe recreates each on macOS as a LINEAR single-plane ARGB/XRGB buffer in shared
//! memory, which tpd maps once per buffer and uploads like a wl_shm buffer.

use std::os::fd::AsRawFd;

use anyhow::{Context, Result, ensure};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer, Format, Fourcc, Modifier};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState};

use crate::state::Tpd;

const FORMATS: [Fourcc; 2] = [Fourcc::Argb8888, Fourcc::Xrgb8888];

/// The global, version 4 with feedback: nested compositors (Hyprland) require it. tpd has no
/// DRM device; the main device is 0 and waypipe's Linux side announces its own render node.
pub fn create_global(display: &DisplayHandle) -> Result<(DmabufState, DmabufGlobal)> {
    let formats = FORMATS.map(|code| Format { code, modifier: Modifier::Linear });
    let feedback = DmabufFeedbackBuilder::new(0, formats)
        .build()
        .context("DMABUF format table")?;
    let mut state = DmabufState::new();
    let global = state.create_global_with_default_feedback::<Tpd>(display, &feedback);
    Ok((state, global))
}

/// Whether tpd can show a DMABUF: what the global advertises, in one plane.
pub fn supported(dmabuf: &Dmabuf) -> bool {
    let format = dmabuf.format();
    FORMATS.contains(&format.code) && format.modifier == Modifier::Linear && dmabuf.num_planes() == 1
}

/// A DMABUF's pixels, mapped read-only for as long as its wl_buffer lives.
pub struct Mapping {
    base: *mut libc::c_void,
    length: usize,
    offset: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub opaque: bool,
}

impl Mapping {
    pub fn new(dmabuf: &Dmabuf) -> Result<Self> {
        ensure!(supported(dmabuf), "unsupported DMABUF {:?}", dmabuf.format());
        let fd = dmabuf.handles().next().context("DMABUF without a plane")?;
        let offset = dmabuf.offsets().next().context("DMABUF without an offset")? as usize;
        let stride = dmabuf.strides().next().context("DMABUF without a stride")? as usize;
        let (width, height) = (dmabuf.width() as usize, dmabuf.height() as usize);
        ensure!(stride >= width * 4, "DMABUF stride {stride} below width {width}");
        let length = offset + stride * height;
        let base = unsafe {
            libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        ensure!(base != libc::MAP_FAILED, "mmap DMABUF: {}", std::io::Error::last_os_error());
        Ok(Self {
            base,
            length,
            offset,
            width,
            height,
            stride,
            opaque: dmabuf.format().code == Fourcc::Xrgb8888,
        })
    }

    pub fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.base.cast::<u8>().add(self.offset), self.length - self.offset) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base, self.length) };
    }
}
