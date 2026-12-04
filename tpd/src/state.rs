//! Compositor state and the Wayland protocol handlers.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use anyhow::Result;
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode};
use smithay::input::pointer::{AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, with_states,
};
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState};
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::{delegate_compositor, delegate_seat, delegate_shm, delegate_xdg_shell};
use tracing::{info, warn};

use crate::input::InputEvent;
use crate::iomfb::Framebuffer;
use crate::renderer::{Placement, Renderer, Texture};

const GAP: usize = 16;
const BACKGROUND: [f64; 4] = [0.08, 0.09, 0.11, 1.0];
/// Linux BTN_LEFT; HID button n maps to BTN_LEFT + n - 1 (left, right, middle).
const BTN_LEFT: u32 = 0x110;

pub struct Tpd {
    pub display: DisplayHandle,
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    shm_state: ShmState,
    seat_state: SeatState<Tpd>,
    /// Keeps the wl_seat global alive; input goes through `keyboard` and `pointer`.
    _seat: Seat<Tpd>,
    keyboard: KeyboardHandle<Tpd>,
    pointer: PointerHandle<Tpd>,
    framebuffer: Framebuffer,
    renderer: Renderer,
    /// Toplevels in creation order; the layout tiles them left to right.
    windows: Vec<ToplevelSurface>,
    textures: HashMap<ObjectId, Texture>,
    frame_callbacks: Vec<WlCallback>,
    /// Pointer position in display pixels.
    pointer_location: Point<f64, Logical>,
    /// HID buttons currently down; devices may report a button in several elements.
    pressed_buttons: HashSet<u32>,
    cursor: Texture,
    needs_redraw: bool,
    started: Instant,
}

impl Tpd {
    pub fn new(display: DisplayHandle, framebuffer: Framebuffer, renderer: Renderer) -> Result<Self> {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display, "seat0");
        // Layouts come from XKB_CONFIG_ROOT (set by main to tpd's bundled xkeyboard-config).
        let keyboard = seat
            .add_keyboard(Default::default(), 400, 30)
            .map_err(|error| anyhow::anyhow!("keyboard: {error:?}"))?;
        let pointer = seat.add_pointer();
        let cursor = renderer.upload_rgba(&cursor_arrow(), CURSOR_WIDTH, CURSOR_HEIGHT)?;
        let pointer_location = ((framebuffer.width / 2) as f64, (framebuffer.height / 2) as f64).into();
        Ok(Self {
            compositor_state: CompositorState::new::<Tpd>(&display),
            xdg_shell_state: XdgShellState::new::<Tpd>(&display),
            shm_state: ShmState::new::<Tpd>(&display, []),
            seat_state,
            _seat: seat,
            keyboard,
            pointer,
            display,
            framebuffer,
            renderer,
            windows: Vec::new(),
            textures: HashMap::new(),
            frame_callbacks: Vec::new(),
            pointer_location,
            pressed_buttons: HashSet::new(),
            cursor,
            needs_redraw: true,
            started: Instant::now(),
        })
    }

    fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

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

    /// The window under `point` and its origin in display pixels.
    fn window_under(&self, point: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.windows.iter().enumerate().find_map(|(index, window)| {
            let (x, y, _, _) = self.slot(index);
            let texture = self.textures.get(&window.wl_surface().id())?;
            let inside = point.x >= x as f64
                && point.y >= y as f64
                && point.x < (x + texture.width) as f64
                && point.y < (y + texture.height) as f64;
            inside.then(|| (window.wl_surface().clone(), (x as f64, y as f64).into()))
        })
    }

    fn set_keyboard_focus(&mut self, surface: Option<WlSurface>) {
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != surface {
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
    }

    pub fn handle_input(&mut self, event: InputEvent) {
        let time = self.now();
        let serial = SERIAL_COUNTER.next_serial();
        match event {
            InputEvent::Key { code, pressed } => {
                let state = if pressed { KeyState::Pressed } else { KeyState::Released };
                let keyboard = self.keyboard.clone();
                keyboard.input::<(), _>(self, Keycode::new(code + 8), state, serial, time, |_, _, _| {
                    FilterResult::Forward
                });
            }
            InputEvent::PointerAbsolute { x, y } => {
                let width = self.framebuffer.width as f64;
                let height = self.framebuffer.height as f64;
                let location = Point::from((
                    x.map_or(self.pointer_location.x, |x| x * (width - 1.0)),
                    y.map_or(self.pointer_location.y, |y| y * (height - 1.0)),
                ));
                self.move_pointer(location, serial, time);
            }
            InputEvent::PointerRelative { dx, dy } => {
                let location = Point::from((
                    (self.pointer_location.x + dx).clamp(0.0, self.framebuffer.width as f64 - 1.0),
                    (self.pointer_location.y + dy).clamp(0.0, self.framebuffer.height as f64 - 1.0),
                ));
                self.move_pointer(location, serial, time);
            }
            InputEvent::Button { button, pressed } => {
                let changed = if pressed {
                    self.pressed_buttons.insert(button)
                } else {
                    self.pressed_buttons.remove(&button)
                };
                if !changed {
                    return;
                }
                if pressed {
                    let focus = self.window_under(self.pointer_location).map(|(surface, _)| surface);
                    self.set_keyboard_focus(focus);
                }
                let state = if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                let pointer = self.pointer.clone();
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial,
                        time,
                        button: BTN_LEFT + button - 1,
                        state,
                    },
                );
                pointer.frame(self);
            }
            InputEvent::Scroll { vertical } => {
                // Wheel away from the user scrolls content up: negative in Wayland's axis direction.
                let frame = AxisFrame::new(time)
                    .source(AxisSource::Wheel)
                    .value(Axis::Vertical, -vertical * 15.0)
                    .v120(Axis::Vertical, (-vertical * 120.0) as i32);
                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
        }
    }

    fn move_pointer(&mut self, location: Point<f64, Logical>, serial: Serial, time: u32) {
        self.pointer_location = location;
        let focus = self.window_under(location);
        let pointer = self.pointer.clone();
        pointer.motion(self, focus, &MotionEvent { location, serial, time });
        pointer.frame(self);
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
        let mut placements: Vec<Placement> = self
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
        placements.push(Placement {
            texture: &self.cursor,
            x: self.pointer_location.x as f32,
            y: self.pointer_location.y as f32,
        });
        let surface = self.renderer.render(BACKGROUND, &placements)?;
        self.framebuffer.present(surface)
    }

    pub fn tick(&mut self) -> Result<()> {
        if self.needs_redraw {
            self.redraw()?;
            self.needs_redraw = false;
        }
        let time = self.now();
        for callback in self.frame_callbacks.drain(..) {
            callback.done(time);
        }
        Ok(())
    }
}

const CURSOR_WIDTH: usize = 24;
const CURSOR_HEIGHT: usize = 36;

/// A classic arrow: white with a black outline, premultiplied BGRA, tip at (0, 0).
fn cursor_arrow() -> Vec<u8> {
    let mut pixels = vec![0u8; CURSOR_WIDTH * CURSOR_HEIGHT * 4];
    // Arrow body: rows 0..=26 widen by one pixel per row (up to 19), then a narrow tail.
    let inside = |x: i32, y: i32| -> bool {
        if y < 27 {
            x >= 0 && x <= y * 2 / 3
        } else {
            (y - 27) < 9 && x >= 5 + (y - 27) / 2 && x <= 9 + (y - 27) / 2
        }
    };
    for y in 0..CURSOR_HEIGHT as i32 {
        for x in 0..CURSOR_WIDTH as i32 {
            if !inside(x, y) {
                continue;
            }
            let edge = !inside(x - 1, y) || !inside(x + 1, y) || !inside(x, y - 1) || !inside(x, y + 1);
            let value = if edge { 0 } else { 255 };
            let offset = (y as usize * CURSOR_WIDTH + x as usize) * 4;
            pixels[offset..offset + 4].copy_from_slice(&[value, value, value, 255]);
        }
    }
    pixels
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
        let focus = surface.wl_surface().clone();
        self.windows.push(surface);
        self.relayout();
        self.set_keyboard_focus(Some(focus));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        info!("toplevel {} closed", surface.wl_surface().id());
        self.windows.retain(|window| window != &surface);
        self.textures.remove(&surface.wl_surface().id());
        self.relayout();
        let next = self.windows.last().map(|window| window.wl_surface().clone());
        self.set_keyboard_focus(next);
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

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&WlSurface>) {
        info!(
            "keyboard focus: {}",
            focused.map_or("none".into(), |surface| surface.id().to_string())
        );
    }

    // Client cursor surfaces are not drawn yet; tpd's arrow is always shown.
    fn cursor_image(&mut self, _seat: &Seat<Self>, _image: CursorImageStatus) {}
}

delegate_compositor!(Tpd);
delegate_shm!(Tpd);
delegate_xdg_shell!(Tpd);
delegate_seat!(Tpd);

#[derive(Default)]
pub struct ClientState {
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
