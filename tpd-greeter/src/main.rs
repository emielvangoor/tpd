//! tpd-greeter: the login screen. A fullscreen xdg toplevel that logs in through the greetd IPC
//! protocol on $GREETD_SOCK (tpd serves it; any greetd greeter works with tpd and this one works
//! with greetd). tpd starts it as an unprivileged user with the Wayland connection on
//! $WAYLAND_SOCKET.

mod draw;
mod login;

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result, ensure};
use greetd_ipc::codec::SyncCodec;
use greetd_ipc::{Request, Response};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use xkbcommon::xkb;

use crate::draw::{Canvas, Color};
use crate::login::{Login, Note, Stage, Transport};

const BACKGROUND: Color = Color::rgb(0x14161c);
const FIELD: Color = Color::rgb(0x2b303b);
const FOCUS: Color = Color::rgb(0x5e81ac);
const TEXT: Color = Color::rgb(0xeceff4);
const MUTED: Color = Color::rgb(0x8a93a6);
const ERROR: Color = Color::rgb(0xbf616a);

/// greetd's socket: one request, one response.
struct Greetd(UnixStream);

impl Transport for Greetd {
    fn request(&mut self, request: Request) -> Result<Response> {
        request.write_to(&mut self.0)?;
        Ok(Response::read_from(&mut self.0)?)
    }
}

/// Two buffers in one shared-memory pool, redrawn whenever the screen changes.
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
    fn new(shm: &WlShm, qh: &QueueHandle<Greeter>, width: i32, height: i32) -> Result<Self> {
        let frame = (width * 4 * height) as usize;
        let length = frame * 2;
        // macOS has no memfd: an anonymous POSIX shm object, unlinked right away.
        let name = std::ffi::CString::new(format!("/tpd-greeter-{}", std::process::id()))?;
        let fd = unsafe { libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600) };
        ensure!(fd >= 0, "shm_open: {}", std::io::Error::last_os_error());
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        unsafe { libc::shm_unlink(name.as_ptr()) };
        ensure!(
            unsafe { libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) } == 0,
            "ftruncate: {}",
            std::io::Error::last_os_error()
        );
        let memory = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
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
                wl_shm::Format::Argb8888,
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

struct Keyboard {
    context: xkb::Context,
    state: Option<xkb::State>,
}

struct Greeter {
    login: Login<Greetd>,
    hostname: String,
    shm: WlShm,
    surface: WlSurface,
    keyboard: Keyboard,
    /// Logical size from the toplevel's configure.
    size: (i32, i32),
    scale: i32,
    buffers: Option<Buffers>,
    configured: bool,
    dirty: bool,
    running: bool,
}

impl Greeter {
    fn draw(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        if !self.configured {
            return Ok(());
        }
        let (width, height) = (self.size.0 * self.scale, self.size.1 * self.scale);
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.width, b.height) != (width, height))
        {
            self.buffers = Some(Buffers::new(&self.shm, qh, width, height)?);
        }
        let buffers = self.buffers.as_mut().expect("just created");
        let Some(index) = buffers.busy.iter().position(|busy| !busy) else {
            // Both buffers are on screen; the next release redraws.
            return Ok(());
        };
        let frame = (width * 4 * height) as usize;
        let memory = unsafe { buffers.memory.add(index * frame) };
        let canvas = Canvas::new(memory, width as usize, height as usize, self.scale as f64);
        paint(&canvas, &self.login, &self.hostname, self.size);
        canvas.finish();
        buffers.busy[index] = true;
        self.surface.set_buffer_scale(self.scale);
        self.surface.attach(Some(&buffers.buffers[index]), 0, 0);
        self.surface.damage_buffer(0, 0, width, height);
        self.surface.commit();
        self.dirty = false;
        Ok(())
    }

    fn key(&mut self, key: u32) -> Result<()> {
        let Some(state) = self.keyboard.state.as_ref() else {
            return Ok(());
        };
        // Wayland keys are evdev codes; XKB keycodes are evdev + 8.
        let code = xkb::Keycode::new(key + 8);
        let symbol = state.key_get_one_sym(code);
        let field = match self.login.stage {
            Stage::Username => &mut self.login.username,
            Stage::Answer { .. } => &mut self.login.input,
            Stage::Done => return Ok(()),
        };
        match symbol {
            xkb::Keysym::Return | xkb::Keysym::KP_Enter => {
                self.login.submit()?;
                if self.login.stage == Stage::Done {
                    self.running = false;
                }
            }
            xkb::Keysym::BackSpace => {
                field.pop();
            }
            xkb::Keysym::Escape => self.login.cancel()?,
            _ => {
                let text = state.key_get_utf8(code);
                if !text.is_empty() && !text.chars().any(char::is_control) {
                    field.push_str(&text);
                }
            }
        }
        self.dirty = true;
        Ok(())
    }
}

/// The screen: name of the machine, the user name field, the prompt field and a message.
fn paint(canvas: &Canvas, login: &Login<Greetd>, hostname: &str, (width, height): (i32, i32)) {
    let (width, height) = (width as f64, height as f64);
    canvas.fill(0.0, 0.0, width, height, BACKGROUND);
    let center = width / 2.0;
    let top = height / 2.0 - 120.0;
    canvas.text_centered(center, top, "tpd", 40.0, true, TEXT);
    canvas.text_centered(center, top + 28.0, hostname, 14.0, false, MUTED);

    let field_width = 320.0;
    let left = center - field_width / 2.0;
    let field = |y: f64, focused: bool, text: &str, placeholder: &str| {
        if focused {
            canvas.rounded(left - 2.0, y - 2.0, field_width + 4.0, 44.0, 10.0, FOCUS);
        }
        canvas.rounded(left, y, field_width, 40.0, 8.0, FIELD);
        let (shown, color) = if text.is_empty() {
            (placeholder, MUTED)
        } else {
            (text, TEXT)
        };
        let advance = canvas.text(left + 14.0, y + 26.0, shown, 15.0, false, color);
        if focused {
            let caret = if text.is_empty() { 0.0 } else { advance };
            canvas.fill(left + 14.0 + caret + 1.0, y + 11.0, 2.0, 18.0, TEXT);
        }
    };
    let answering = matches!(login.stage, Stage::Answer { .. });
    field(height / 2.0 - 40.0, !answering, &login.username, "User name");
    if let Stage::Answer { prompt, secret } = &login.stage {
        let shown = if *secret {
            "•".repeat(login.input.chars().count())
        } else {
            login.input.clone()
        };
        field(height / 2.0 + 12.0, true, &shown, prompt.trim_end_matches(':'));
    }
    match &login.note {
        Some(Note::Error(text)) => canvas.text_centered(center, height / 2.0 + 90.0, text, 14.0, false, ERROR),
        Some(Note::Info(text)) => canvas.text_centered(center, height / 2.0 + 90.0, text, 14.0, false, MUTED),
        None => {}
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Greeter {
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

impl Dispatch<XdgWmBase, ()> for Greeter {
    fn event(_: &mut Self, base: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for Greeter {
    fn event(
        greeter: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            greeter.configured = true;
            greeter.dirty = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Greeter {
    fn event(
        greeter: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // Fullscreen: tpd sends the output's size.
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                greeter.size = (width, height);
            }
            xdg_toplevel::Event::Close => greeter.running = false,
            _ => {}
        }
    }
}

/// wl_compositor 6: the scale to render at comes with the surface.
impl Dispatch<WlSurface, ()> for Greeter {
    fn event(greeter: &mut Self, _: &WlSurface, event: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_surface::Event::PreferredBufferScale { factor } = event {
            greeter.scale = factor.max(1);
            greeter.dirty = true;
        }
    }
}

impl Dispatch<WlBuffer, usize> for Greeter {
    fn event(
        greeter: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some(buffers) = greeter.buffers.as_mut().filter(|b| &b.buffers[*index] == buffer)
        {
            buffers.busy[*index] = false;
        }
    }
}

impl Dispatch<WlSeat, ()> for Greeter {
    fn event(_: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && capabilities.contains(wl_seat::Capability::Keyboard)
        {
            seat.get_keyboard(qh, ());
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Greeter {
    fn event(
        greeter: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let result = match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => greeter.keymap(fd, size as usize),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(state) = greeter.keyboard.state.as_mut() {
                    state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
                Ok(())
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => greeter.key(key),
            _ => Ok(()),
        };
        if let Err(error) = result {
            eprintln!("tpd-greeter: {error:#}");
            greeter.running = false;
        }
    }
}

impl Greeter {
    /// The compositor's XKB keymap. Shared mapping: macOS refuses MAP_PRIVATE on POSIX shm.
    fn keymap(&mut self, fd: OwnedFd, size: usize) -> Result<()> {
        let memory = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        ensure!(
            memory != libc::MAP_FAILED,
            "mmap keymap: {}",
            std::io::Error::last_os_error()
        );
        let bytes = unsafe { std::slice::from_raw_parts(memory as *const u8, size) };
        let text = String::from_utf8_lossy(bytes.split(|&b| b == 0).next().unwrap_or_default()).into_owned();
        unsafe { libc::munmap(memory, size) };
        let keymap = xkb::Keymap::new_from_string(
            &self.keyboard.context,
            text,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .context("compile keymap")?;
        self.keyboard.state = Some(xkb::State::new(&keymap));
        Ok(())
    }
}

delegate_noop!(Greeter: ignore WlCompositor);
delegate_noop!(Greeter: ignore WlShm);
delegate_noop!(Greeter: ignore WlShmPool);

fn hostname() -> String {
    let mut buffer = [0u8; 256];
    unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    let name = String::from_utf8_lossy(buffer.split(|&b| b == 0).next().unwrap_or_default()).into_owned();
    name.trim_end_matches(".local").to_owned()
}

fn main() -> Result<()> {
    let socket = std::env::var("GREETD_SOCK").context("GREETD_SOCK is not set")?;
    let greetd = UnixStream::connect(&socket).with_context(|| format!("connect {socket}"))?;
    let connection = Connection::connect_to_env().context("connect to the compositor")?;
    let (globals, mut queue) = registry_queue_init::<Greeter>(&connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 6..=6, ()).context("wl_compositor")?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).context("wl_shm")?;
    let wm_base: XdgWmBase = globals.bind(&qh, 1..=6, ()).context("xdg_wm_base")?;
    let _seat: WlSeat = globals.bind(&qh, 1..=7, ()).context("wl_seat")?;

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title("tpd".into());
    toplevel.set_app_id("tpd-greeter".into());
    toplevel.set_fullscreen(None);
    surface.commit();

    let mut greeter = Greeter {
        login: Login::new(Greetd(greetd)),
        hostname: hostname(),
        shm,
        surface,
        keyboard: Keyboard {
            context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            state: None,
        },
        size: (0, 0),
        scale: 1,
        buffers: None,
        configured: false,
        dirty: false,
        running: true,
    };
    while greeter.running {
        queue.blocking_dispatch(&mut greeter)?;
        if greeter.dirty {
            greeter.draw(&qh)?;
        }
    }
    toplevel.destroy();
    xdg_surface.destroy();
    Ok(())
}
