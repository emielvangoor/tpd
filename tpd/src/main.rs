//! tpd: a Wayland compositor that owns the macOS display through IOMobileFramebuffer and renders
//! with Metal. M1: xdg toplevels with wl_shm buffers, tiled in equal columns.

mod iomfb;
mod renderer;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
use smithay::utils::Serial;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, with_states,
};
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState};
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::wayland::socket::ListeningSocketSource;
use smithay::{delegate_compositor, delegate_seat, delegate_shm, delegate_xdg_shell};
use tracing::{info, warn};

use crate::iomfb::Framebuffer;
use crate::renderer::{Placement, Renderer, Texture};

/// Frame period until presentation is paced by IOMFB vsync notifications.
const FRAME: Duration = Duration::from_millis(16);
const GAP: usize = 16;
const BACKGROUND: [f64; 4] = [0.08, 0.09, 0.11, 1.0];

struct Tpd {
    display: DisplayHandle,
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    shm_state: ShmState,
    seat_state: SeatState<Tpd>,
    /// Advertised so xdg_shell clients can bind it; devices are attached in M2.
    _seat: Seat<Tpd>,
    framebuffer: Framebuffer,
    renderer: Renderer,
    /// Mapped and unmapped toplevels in creation order; the layout tiles them left to right.
    windows: Vec<ToplevelSurface>,
    textures: HashMap<ObjectId, Texture>,
    frame_callbacks: Vec<WlCallback>,
    needs_redraw: bool,
    started: Instant,
}

impl Tpd {
    /// Equal-width columns across the display, `GAP` pixels apart and from the edges.
    fn slot(&self, index: usize) -> (usize, usize, usize, usize) {
        let count = self.windows.len().max(1);
        let width = (self.framebuffer.width - GAP * (count + 1)) / count;
        let height = self.framebuffer.height - 2 * GAP;
        (GAP + index * (width + GAP), GAP, width, height)
    }

    fn relayout(&mut self) {
        for (index, window) in self.windows.iter().enumerate() {
            let (_, _, width, height) = self.slot(index);
            window.with_pending_state(|state| {
                state.size = Some((width as i32, height as i32).into());
                state.states.set(xdg_toplevel::State::TiledLeft);
                state.states.set(xdg_toplevel::State::TiledRight);
                state.states.set(xdg_toplevel::State::TiledTop);
                state.states.set(xdg_toplevel::State::TiledBottom);
            });
            if window.is_initial_configure_sent() {
                window.send_pending_configure();
            }
        }
        self.needs_redraw = true;
    }

    fn import(&mut self, surface: &WlSurface, buffer: &WlBuffer) {
        let id = surface.id();
        let reuse = self.textures.remove(&id);
        let uploaded = with_buffer_contents(buffer, |pointer, length, data| {
            let opaque = match data.format {
                wl_shm::Format::Argb8888 => false,
                wl_shm::Format::Xrgb8888 => true,
                other => anyhow::bail!("unsupported shm format {other:?}"),
            };
            let pixels =
                unsafe { std::slice::from_raw_parts(pointer.add(data.offset as usize), length - data.offset as usize) };
            self.renderer.upload(
                reuse,
                pixels,
                data.width as usize,
                data.height as usize,
                data.stride as usize,
                opaque,
            )
        });
        match uploaded {
            Ok(Ok(texture)) => {
                self.textures.insert(id, texture);
            }
            Ok(Err(error)) => warn!("buffer of {id} not imported: {error:#}"),
            Err(error) => warn!("buffer of {id} is not a shm buffer: {error}"),
        }
        buffer.release();
        self.needs_redraw = true;
    }

    fn redraw(&mut self) -> Result<()> {
        let slots: Vec<_> = (0..self.windows.len()).map(|index| self.slot(index)).collect();
        let placements: Vec<Placement> = self
            .windows
            .iter()
            .zip(slots)
            .filter_map(|(window, (x, y, _, _))| {
                let texture = self.textures.get(&window.wl_surface().id())?;
                Some(Placement {
                    texture,
                    x: x as f32,
                    y: y as f32,
                })
            })
            .collect();
        let surface = self.renderer.render(BACKGROUND, &placements)?;
        self.framebuffer.present(surface)
    }

    fn tick(&mut self) -> Result<()> {
        if self.needs_redraw {
            self.redraw()?;
            self.needs_redraw = false;
        }
        let time = self.started.elapsed().as_millis() as u32;
        for callback in self.frame_callbacks.drain(..) {
            callback.done(time);
        }
        Ok(())
    }
}

impl CompositorHandler for Tpd {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every client is inserted with ClientState")
            .compositor
    }

    fn commit(&mut self, surface: &WlSurface) {
        if let Some(window) = self.windows.iter().find(|window| window.wl_surface() == surface)
            && !window.is_initial_configure_sent()
        {
            window.send_configure();
        }
        let (buffer, callbacks) = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let current = attributes.current();
            (current.buffer.take(), std::mem::take(&mut current.frame_callbacks))
        });
        self.frame_callbacks.extend(callbacks);
        match buffer {
            Some(BufferAssignment::NewBuffer(buffer)) => self.import(surface, &buffer),
            Some(BufferAssignment::Removed) => {
                self.textures.remove(&surface.id());
                self.needs_redraw = true;
            }
            None => {}
        }
    }
}

impl BufferHandler for Tpd {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for Tpd {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl XdgShellHandler for Tpd {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        info!("new toplevel {}", surface.wl_surface().id());
        self.windows.push(surface);
        self.relayout();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        info!("toplevel {} closed", surface.wl_surface().id());
        self.windows.retain(|window| window != &surface);
        self.textures.remove(&surface.wl_surface().id());
        self.relayout();
    }

    // Popups are not drawn yet (M3); acknowledging them keeps clients from stalling.
    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        let _ = surface.send_configure();
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| state.positioner = positioner);
        surface.send_repositioned(token);
    }
}

impl SeatHandler for Tpd {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Tpd> {
        &mut self.seat_state
    }
}

delegate_compositor!(Tpd);
delegate_shm!(Tpd);
delegate_xdg_shell!(Tpd);
delegate_seat!(Tpd);

#[derive(Default)]
struct ClientState {
    compositor: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, id: ClientId) {
        info!("client {id:?} connected");
    }

    fn disconnected(&self, id: ClientId, reason: DisconnectReason) {
        info!("client {id:?} disconnected: {reason:?}");
    }
}

/// Wayland sockets live in XDG_RUNTIME_DIR; a daemon without a login session has none.
fn ensure_runtime_dir() -> Result<()> {
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
        return Ok(());
    }
    let dir = format!("/tmp/tpd-runtime-{}", unsafe { libc::getuid() });
    std::fs::create_dir_all(&dir).with_context(|| format!("create {dir}"))?;
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
    Ok(())
}

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).init();
    ensure_runtime_dir()?;

    let framebuffer = Framebuffer::open()?;
    info!(
        "display: {} {}x{}",
        framebuffer.service_class, framebuffer.width, framebuffer.height
    );
    let renderer = Renderer::new(&framebuffer)?;

    let mut event_loop: EventLoop<Tpd> = EventLoop::try_new()?;
    let display: Display<Tpd> = Display::new()?;
    let handle = display.handle();

    let socket = ListeningSocketSource::new_auto()?;
    info!(
        "WAYLAND_DISPLAY={} XDG_RUNTIME_DIR={}",
        socket.socket_name().to_string_lossy(),
        std::env::var("XDG_RUNTIME_DIR")?
    );
    event_loop
        .handle()
        .insert_source(socket, |stream, _, tpd| {
            if let Err(error) = tpd.display.insert_client(stream, Arc::new(ClientState::default())) {
                warn!("rejected client: {error}");
            }
        })
        .map_err(|e| e.error)?;
    event_loop
        .handle()
        .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, tpd| {
            // Safety: the display is not dropped while the event loop runs.
            unsafe { display.get_mut().dispatch_clients(tpd)? };
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.error)?;
    event_loop
        .handle()
        .insert_source(Timer::from_duration(FRAME), |_, _, tpd| {
            if let Err(error) = tpd.tick() {
                warn!("frame failed: {error:#}");
            }
            TimeoutAction::ToDuration(FRAME)
        })
        .map_err(|e| e.error)?;

    let mut seat_state = SeatState::new();
    let seat = seat_state.new_wl_seat(&handle, "seat0");
    let mut tpd = Tpd {
        compositor_state: CompositorState::new::<Tpd>(&handle),
        xdg_shell_state: XdgShellState::new::<Tpd>(&handle),
        shm_state: ShmState::new::<Tpd>(&handle, []),
        seat_state,
        _seat: seat,
        display: handle,
        framebuffer,
        renderer,
        windows: Vec::new(),
        textures: HashMap::new(),
        frame_callbacks: Vec::new(),
        needs_redraw: true,
        started: Instant::now(),
    };
    event_loop.run(None, &mut tpd, |tpd| {
        if let Err(error) = tpd.display.flush_clients() {
            warn!("flush_clients: {error}");
        }
    })?;
    Ok(())
}
