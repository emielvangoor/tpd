//! A minimal Wayland client for bringing up tpd: one xdg toplevel filled with an animated gradient
//! from wl_shm buffers, redrawn on every frame callback. Prints its frame rate and every keyboard
//! and pointer event to stderr; each key press shifts the hue by 60 degrees.
//!
//! Usage: tpd-demo-client [hue 0-360]

use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

/// Two buffers of one size in one shared-memory pool.
struct Buffers {
    width: i32,
    height: i32,
    memory: *mut u8,
    length: usize,
    pool: WlShmPool,
    buffers: [WlBuffer; 2],
    busy: [bool; 2],
}

impl Buffers {
    fn new(shm: &WlShm, qh: &QueueHandle<Demo>, width: i32, height: i32) -> Result<Self> {
        let frame = (width * 4 * height) as usize;
        let length = frame * 2;
        // macOS has no memfd: an anonymous POSIX shm object, unlinked right away.
        let name = std::ffi::CString::new(format!("/tpd-demo-{}-{width}x{height}", std::process::id()))?;
        let fd = unsafe { libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600) };
        ensure!(fd >= 0, "shm_open: {}", std::io::Error::last_os_error());
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        unsafe { libc::shm_unlink(name.as_ptr()) };
        ensure!(
            unsafe { libc::ftruncate(std::os::fd::AsRawFd::as_raw_fd(&fd), length as libc::off_t) } == 0,
            "ftruncate: {}",
            std::io::Error::last_os_error()
        );
        let memory = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                std::os::fd::AsRawFd::as_raw_fd(&fd),
                0,
            )
        };
        ensure!(memory != libc::MAP_FAILED, "mmap: {}", std::io::Error::last_os_error());
        let pool = shm.create_pool(fd.as_fd(), length as i32, qh, ());
        let buffers = [0, 1].map(|index| {
            pool.create_buffer(
                index * frame as i32,
                width,
                height,
                width * 4,
                wl_shm::Format::Xrgb8888,
                qh,
                index as usize,
            )
        });
        Ok(Self {
            width,
            height,
            memory: memory.cast(),
            length,
            pool,
            buffers,
            busy: [false; 2],
        })
    }
}

impl Drop for Buffers {
    fn drop(&mut self) {
        for buffer in &self.buffers {
            buffer.destroy();
        }
        self.pool.destroy();
        unsafe { libc::munmap(self.memory.cast(), self.length) };
    }
}

struct Demo {
    hue: f32,
    shm: WlShm,
    surface: WlSurface,
    xdg_surface: XdgSurface,
    size: (i32, i32),
    buffers: Option<Buffers>,
    running: bool,
    started: Instant,
    frames: u32,
    last_report: Instant,
}

impl Demo {
    fn draw(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        let (width, height) = self.size;
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.width, b.height) != (width, height))
        {
            self.buffers = Some(Buffers::new(&self.shm, qh, width, height)?);
        }
        let buffers = self.buffers.as_mut().expect("just created");
        let Some(index) = buffers.busy.iter().position(|busy| !busy) else {
            return Ok(()); // both held by the compositor; the next release or frame redraws
        };
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(
                buffers.memory.add(index * (width * height) as usize * 4).cast::<u32>(),
                (width * height) as usize,
            )
        };
        let t = self.started.elapsed().as_secs_f32();
        let stripe = ((t * 300.0) as i32).rem_euclid(width + height);
        for y in 0..height {
            for x in 0..width {
                let on_stripe = (x + y - stripe).abs() < 24;
                let shade = (x as f32 / width as f32 + y as f32 / height as f32) * 0.5;
                pixels[(y * width + x) as usize] = if on_stripe {
                    0xFFFF_FFFF
                } else {
                    hsv(self.hue + shade * 60.0 + t * 20.0, 0.7, 0.35 + shade * 0.5)
                };
            }
        }
        self.surface.attach(Some(&buffers.buffers[index]), 0, 0);
        self.surface.damage_buffer(0, 0, width, height);
        self.surface.frame(qh, ());
        self.surface.commit();
        buffers.busy[index] = true;

        self.frames += 1;
        let since = self.last_report.elapsed().as_secs_f32();
        if since >= 2.0 {
            eprintln!(
                "tpd-demo-client: {width}x{height}, {:.1} fps",
                self.frames as f32 / since
            );
            self.frames = 0;
            self.last_report = Instant::now();
        }
        Ok(())
    }
}

fn hsv(hue: f32, saturation: f32, value: f32) -> u32 {
    let h = hue.rem_euclid(360.0) / 60.0;
    let c = value * saturation;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = value - c;
    let byte = |v: f32| ((v + m) * 255.0) as u32;
    0xFF00_0000 | byte(r) << 16 | byte(g) << 8 | byte(b)
}

impl Dispatch<WlRegistry, GlobalListContents> for Demo {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for Demo {
    fn event(_: &mut Self, base: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Demo {
    fn event(
        demo: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                demo.size = (width, height)
            }
            xdg_toplevel::Event::Close => demo.running = false,
            _ => {}
        }
    }
}

impl Dispatch<XdgSurface, ()> for Demo {
    fn event(
        demo: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            if let Err(error) = demo.draw(qh) {
                eprintln!("tpd-demo-client: draw failed: {error:#}");
                demo.running = false;
            }
        }
    }
}

impl Dispatch<WlCallback, ()> for Demo {
    fn event(
        demo: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Err(error) = demo.draw(qh)
        {
            eprintln!("tpd-demo-client: draw failed: {error:#}");
            demo.running = false;
        }
    }
}

impl Dispatch<WlBuffer, usize> for Demo {
    fn event(
        demo: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some(buffers) = demo.buffers.as_mut().filter(|b| &b.buffers[*index] == buffer)
        {
            buffers.busy[*index] = false;
        }
    }
}

impl Dispatch<WlSeat, ()> for Demo {
    fn event(_: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            eprintln!("tpd-demo-client: seat capabilities {capabilities:?}");
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
            if capabilities.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Demo {
    fn event(
        demo: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, size, .. } => {
                eprintln!("tpd-demo-client: keymap {format:?}, {size} bytes")
            }
            wl_keyboard::Event::Enter { .. } => eprintln!("tpd-demo-client: keyboard enter"),
            wl_keyboard::Event::Leave { .. } => eprintln!("tpd-demo-client: keyboard leave"),
            wl_keyboard::Event::Key { key, state, .. } => {
                let pressed = state == WEnum::Value(wl_keyboard::KeyState::Pressed);
                eprintln!(
                    "tpd-demo-client: key {key} {}",
                    if pressed { "pressed" } else { "released" }
                );
                if pressed {
                    demo.hue += 60.0;
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, .. } if mods_depressed != 0 => {
                eprintln!("tpd-demo-client: modifiers {mods_depressed:#x}")
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for Demo {
    fn event(_: &mut Self, _: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_pointer::Event::Enter {
                surface_x, surface_y, ..
            } => {
                eprintln!("tpd-demo-client: pointer enter {surface_x:.0},{surface_y:.0}")
            }
            wl_pointer::Event::Leave { .. } => eprintln!("tpd-demo-client: pointer leave"),
            wl_pointer::Event::Button { button, state, .. } => {
                eprintln!("tpd-demo-client: button {button:#x} {state:?}")
            }
            wl_pointer::Event::Axis { axis, value, .. } => eprintln!("tpd-demo-client: axis {axis:?} {value}"),
            _ => {}
        }
    }
}

delegate_noop!(Demo: ignore WlCompositor);
delegate_noop!(Demo: ignore WlShm);
delegate_noop!(Demo: ignore WlShmPool);
delegate_noop!(Demo: ignore WlSurface);

fn main() -> Result<()> {
    let hue = std::env::args()
        .nth(1)
        .map(|h| h.parse())
        .transpose()
        .context("hue must be a number")?
        .unwrap_or(200.0);
    let connection = Connection::connect_to_env().context("connect to WAYLAND_DISPLAY")?;
    let (globals, mut queue) = registry_queue_init::<Demo>(&connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=4, ()).context("wl_compositor")?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).context("wl_shm")?;
    let base: XdgWmBase = globals.bind(&qh, 1..=3, ()).context("xdg_wm_base")?;
    let _seat: WlSeat = globals.bind(&qh, 1..=7, ()).context("wl_seat")?;

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(format!("tpd demo (hue {hue})"));
    toplevel.set_app_id("dev.tpd.demo".into());
    surface.commit();

    let mut demo = Demo {
        hue,
        shm,
        surface,
        xdg_surface,
        size: (640, 480),
        buffers: None,
        running: true,
        started: Instant::now(),
        frames: 0,
        last_report: Instant::now(),
    };
    while demo.running {
        queue.blocking_dispatch(&mut demo)?;
    }
    demo.xdg_surface.destroy();
    Ok(())
}
