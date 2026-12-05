//! Compositor state: tpd shows one fullscreen window at a time (the greeter before login, the
//! session's desktop, nested Hyprland, after it) and gives it every key and pointer event. Protocol
//! handlers live in `handlers.rs`.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, on_commit_buffer_handler};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{Window, WindowSurfaceType};
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode, keysyms};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, CursorImageSurfaceData, MotionEvent, PointerHandle,
};
use smithay::input::{Seat, SeatState};
use smithay::output::{Mode as OutputMode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::compositor::{CompositorState, TraversalAction, with_states, with_surface_tree_downward};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState, get_dmabuf};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState};
use smithay::wayland::shm::{ShmState, with_buffer_contents};
use tpd_display::ServerEvent;
use tracing::warn;

use crate::config::Config;
use crate::dmabuf::Mapping;
use crate::input::InputEvent;
use crate::iomfb::Framebuffer;
use crate::login::Login;
use crate::renderer::{Placement, Renderer, Texture};
use crate::vm::Vm;

const BACKGROUND: [f64; 4] = [0.08, 0.09, 0.11, 1.0];
/// Linux BTN_LEFT; HID button n maps to BTN_LEFT + n - 1 (left, right, middle).
const BTN_LEFT: u32 = 0x110;

struct SurfaceTexture {
    texture: Texture,
    commit: smithay::backend::renderer::utils::CommitCounter,
}

/// One surface to draw: its texture id, destination and source rectangles in logical units.
struct Draw {
    surface: ObjectId,
    location: Point<f64, Logical>,
    size: (f64, f64),
    /// Source rectangle in buffer-relative fractions.
    src: [f32; 4],
}

pub struct Tpd {
    pub display: DisplayHandle,
    pub socket_name: String,
    pub config: Config,
    pub login: Login,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    _dmabuf_global: DmabufGlobal,
    pub seat_state: SeatState<Tpd>,

    /// Keeps the wl_seat global alive; input goes through `keyboard` and `pointer`.
    _seat: Seat<Tpd>,
    keyboard: KeyboardHandle<Tpd>,
    pointer: PointerHandle<Tpd>,
    /// The panel. Not announced as a wl_output: clients learn its scale from their surfaces
    /// (wl_compositor 6) and its size from their fullscreen configure.
    pub output: Output,
    framebuffer: Framebuffer,
    renderer: Renderer,
    /// The Linux VM's display, with a `[linux]` config section.
    vm: Option<Vm>,

    /// Every toplevel, oldest first: the last one is shown, fullscreen, and has the keyboard.
    windows: Vec<Window>,

    textures: HashMap<ObjectId, SurfaceTexture>,
    /// DMABUFs mapped by their wl_buffer, unmapped when the buffer is destroyed.
    pub dmabuf_mappings: HashMap<ObjectId, Mapping>,
    pointer_location: Point<f64, Logical>,
    /// HID buttons currently down; devices may report a button in several elements.
    pressed_buttons: HashSet<u32>,
    /// Keys whose press was tpd's own binding: their release is swallowed too.
    intercepted_keys: HashSet<u32>,
    pub cursor_status: CursorImageStatus,
    cursor: Texture,
    pub needs_redraw: bool,
    started: Instant,
    handle: LoopHandle<'static, Tpd>,
    /// One output refresh: frames are paced to it, and only drawn when something changed.
    frame_period: Duration,
    frame_scheduled: bool,
    last_frame: Instant,
}

impl Tpd {
    pub fn new(
        display: DisplayHandle,
        handle: LoopHandle<'static, Tpd>,
        socket_name: String,
        config: Config,
        framebuffer: Framebuffer,
        renderer: Renderer,
        vm: Option<Vm>,
    ) -> Result<Self> {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display, "seat0");
        let xkb = smithay::input::keyboard::XkbConfig {
            layout: &config.keyboard.layout,
            variant: &config.keyboard.variant,
            options: config.keyboard.options.clone(),
            ..Default::default()
        };
        let keyboard = seat
            .add_keyboard(xkb, 400, 30)
            .map_err(|error| anyhow::anyhow!("keyboard: {error:?}"))?;
        let pointer = seat.add_pointer();

        // One output: the panel, at 2x on high-density displays.
        let output = Output::new(
            "tpd-0".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Apple".into(),
                model: framebuffer.service_class.clone(),
            },
        );
        let mode = OutputMode {
            size: (framebuffer.width as i32, framebuffer.height as i32).into(),
            refresh: 60_000,
        };
        let scale = if framebuffer.width >= 2560 { 2 } else { 1 };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Integer(scale)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);

        let cursor = renderer.upload_rgba(&cursor_arrow(), CURSOR_WIDTH, CURSOR_HEIGHT)?;
        let (dmabuf_state, dmabuf_global) = crate::dmabuf::create_global(&display)?;
        let logical = output_logical_size(&output);
        let pointer_location = ((logical.0 / 2) as f64, (logical.1 / 2) as f64).into();
        Ok(Self {
            compositor_state: CompositorState::new_v6::<Tpd>(&display),
            xdg_shell_state: XdgShellState::new::<Tpd>(&display),
            shm_state: ShmState::new::<Tpd>(&display, []),
            dmabuf_state,
            _dmabuf_global: dmabuf_global,
            seat_state,
            _seat: seat,
            keyboard,
            pointer,
            output,
            display,
            login: Login::new(handle.clone())?,
            handle,
            frame_period: Duration::from_micros(1_000_000_000 / mode.refresh as u64),
            frame_scheduled: false,
            last_frame: Instant::now(),
            socket_name,
            config,
            framebuffer,
            renderer,
            vm,
            windows: Vec::new(),
            textures: HashMap::new(),
            dmabuf_mappings: HashMap::new(),
            pointer_location,
            pressed_buttons: HashSet::new(),
            intercepted_keys: HashSet::new(),
            cursor_status: CursorImageStatus::default_named(),
            cursor,
            needs_redraw: true,
            started: Instant::now(),
        })
    }

    fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn scale(&self) -> f64 {
        self.output.current_scale().fractional_scale()
    }

    // MARK: windows

    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<&Window> {
        self.windows
            .iter()
            .find(|window| window.wl_surface().as_deref() == Some(surface))
    }

    /// A new toplevel goes on top, fullscreen; its first commit gets the configure.
    pub fn add_window(&mut self, toplevel: ToplevelSurface) {
        let (w, h) = output_logical_size(&self.output);
        toplevel.with_pending_state(|state| {
            state.size = Some((w, h).into());
            state.states.set(xdg_toplevel::State::Fullscreen);
        });
        self.windows.push(Window::new_wayland_window(toplevel));
        self.refresh_focus();
    }

    pub fn remove_window(&mut self, toplevel: &ToplevelSurface) {
        self.windows.retain(|window| window.toplevel() != Some(toplevel));
        self.refresh_focus();
    }

    /// The session ended: its windows are asked to close.
    pub fn close_windows(&self) {
        for window in &self.windows {
            window.toplevel().expect("tpd only has Wayland windows").send_close();
        }
    }

    /// The shown window and where its surface's origin is (its geometry starts at the corner).
    fn top(&self) -> Option<(&Window, Point<f64, Logical>)> {
        let window = self.windows.last()?;
        Some((window, Point::default() - window.geometry().loc.to_f64()))
    }

    /// Keyboard and pointer go to the shown window.
    fn refresh_focus(&mut self) {
        let target = self.windows.last().and_then(|window| window.wl_surface().map(|s| s.into_owned()));
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != target {
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
        self.move_pointer(self.pointer_location, SERIAL_COUNTER.next_serial(), self.now());
    }

    /// The surface under `point` (logical) and its origin.
    fn surface_under(&self, point: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (window, origin) = self.top()?;
        window
            .surface_under(point - origin, WindowSurfaceType::ALL)
            .map(|(surface, loc)| (surface, loc.to_f64() + origin))
    }

    // MARK: input

    pub fn handle_input(&mut self, event: InputEvent) {
        if self.showing_vm() {
            let vm = self.vm.as_mut().expect("showing_vm implies a VM");
            if vm.input(event) {
                self.logout();
            }
            return;
        }
        let time = self.now();
        let serial = SERIAL_COUNTER.next_serial();
        match event {
            InputEvent::Key { code, pressed } => self.handle_key(code, pressed, serial, time),
            InputEvent::PointerAbsolute { x, y } => {
                let (w, h) = output_logical_size(&self.output);
                let location = Point::from((
                    x.map_or(self.pointer_location.x, |x| x * (w as f64 - 1.0)),
                    y.map_or(self.pointer_location.y, |y| y * (h as f64 - 1.0)),
                ));
                self.move_pointer(location, serial, time);
            }
            InputEvent::PointerRelative { dx, dy } => {
                let (w, h) = output_logical_size(&self.output);
                let scale = self.scale();
                let location = Point::from((
                    (self.pointer_location.x + dx / scale).clamp(0.0, w as f64 - 1.0),
                    (self.pointer_location.y + dy / scale).clamp(0.0, h as f64 - 1.0),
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
        let focus = self.surface_under(location);
        let pointer = self.pointer.clone();
        pointer.motion(self, focus, &MotionEvent { location, serial, time });
        pointer.frame(self);
        self.needs_redraw = true;
    }

    /// Every key goes to the shown window, except tpd's one binding: Ctrl+Alt+Backspace logs out
    /// (the desktop owns every other key, Super included).
    fn handle_key(&mut self, code: u32, pressed: bool, serial: Serial, time: u32) {
        if !pressed && self.intercepted_keys.remove(&code) {
            // Keep xkb's state current without telling the client about the release.
            let keyboard = self.keyboard.clone();
            keyboard.input::<(), _>(
                self,
                Keycode::new(code + 8),
                KeyState::Released,
                serial,
                time,
                |_, _, _| FilterResult::Intercept(()),
            );
            return;
        }
        let state = if pressed { KeyState::Pressed } else { KeyState::Released };
        let keyboard = self.keyboard.clone();
        let logout = keyboard.input(
            self,
            Keycode::new(code + 8),
            state,
            serial,
            time,
            |_, modifiers, keysym| {
                let raw = keysym.raw_syms().first().map_or(0, |sym| sym.raw());
                if pressed && modifiers.ctrl && modifiers.alt && raw == keysyms::KEY_BackSpace {
                    FilterResult::Intercept(())
                } else {
                    FilterResult::Forward
                }
            },
        );
        if logout.is_some() {
            self.intercepted_keys.insert(code);
            self.logout();
        }
    }

    // MARK: the VM

    /// The panel shows the VM's surfaces, and its input goes to the VM: a session runs and the
    /// VM has drawn something. Before login and after logout tpd composites its own clients.
    fn showing_vm(&self) -> bool {
        self.login.session_running() && self.vm.as_ref().is_some_and(Vm::shows)
    }

    /// An event from the VM's display server, forwarded from its XPC queue.
    pub fn vm_event(&mut self, event: ServerEvent) {
        let session = self.login.session_running();
        if let Some(vm) = &mut self.vm
            && vm.event(event, session)
        {
            self.needs_redraw = true;
        }
    }

    /// The session ended: the VM lets go of its input and stops the session's desktop.
    pub fn vm_session_ended(&mut self) {
        if let Some(vm) = &mut self.vm {
            vm.session_ended(&self.handle);
            self.needs_redraw = true;
        }
    }

    // MARK: buffers

    /// Uploads the surface's current buffer if it changed since the last upload.
    pub fn import_surface(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        let current = with_states(surface, |states| {
            let data = states.data_map.get::<RendererSurfaceStateUserData>()?.lock().unwrap();
            Some((data.buffer()?.clone(), data.current_commit()))
        });
        let id = surface.id();
        let Some((buffer, commit)) = current else {
            if self.textures.remove(&id).is_some() {
                self.needs_redraw = true;
            }
            return;
        };
        if self.textures.get(&id).is_some_and(|existing| existing.commit == commit) {
            return;
        }
        let reuse = self.textures.remove(&id).map(|existing| existing.texture);
        let uploaded = match get_dmabuf(&buffer) {
            Ok(dmabuf) => self.upload_dmabuf(&buffer, dmabuf, reuse),
            Err(_) => with_buffer_contents(&buffer, |pointer, length, data| {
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
            })
            .map_err(|error| anyhow!("neither a shm buffer nor a DMABUF: {error}"))
            .and_then(|uploaded| uploaded),
        };
        match uploaded {
            Ok(texture) => {
                self.textures.insert(id, SurfaceTexture { texture, commit });
            }
            Err(error) => warn!("buffer of {id} not imported: {error:#}"),
        }
        self.needs_redraw = true;
    }

    /// Uploads a DMABUF, mapped on its first use and kept mapped while the buffer lives.
    fn upload_dmabuf(&mut self, buffer: &WlBuffer, dmabuf: &Dmabuf, reuse: Option<Texture>) -> Result<Texture> {
        let mapping = match self.dmabuf_mappings.entry(buffer.id()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Mapping::new(dmabuf)?),
        };
        self.renderer.upload(
            reuse,
            mapping.pixels(),
            mapping.width,
            mapping.height,
            mapping.stride,
            mapping.opaque,
        )
    }

    // MARK: drawing

    /// Draw list for one surface tree (a surface and its subsurfaces) rooted at `location`.
    fn collect_tree(surface: &WlSurface, location: Point<f64, Logical>, out: &mut Vec<Draw>) {
        with_surface_tree_downward(
            surface,
            location,
            // As Smithay's own renderer does: a surface's view offset is its subsurface position.
            |_, states, location| {
                let view = states
                    .data_map
                    .get::<RendererSurfaceStateUserData>()
                    .and_then(|d| d.lock().unwrap().view());
                match view {
                    Some(view) => TraversalAction::DoChildren(*location + view.offset.to_f64()),
                    None => TraversalAction::SkipChildren,
                }
            },
            |surface, states, location| {
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                    return;
                };
                let data = data.lock().unwrap();
                let (Some(view), Some(buffer_size)) = (data.view(), data.buffer_size()) else {
                    return;
                };
                let location = *location + view.offset.to_f64();
                let (bw, bh) = (buffer_size.w as f64, buffer_size.h as f64);
                let src = [
                    (view.src.loc.x / bw) as f32,
                    (view.src.loc.y / bh) as f32,
                    (view.src.size.w / bw) as f32,
                    (view.src.size.h / bh) as f32,
                ];
                out.push(Draw {
                    surface: surface.id(),
                    location,
                    size: (view.dst.w as f64, view.dst.h as f64),
                    src,
                });
            },
            |_, _, _| true,
        );
    }

    fn scene(&self) -> Vec<Draw> {
        let mut draws = Vec::new();
        if let Some((window, origin)) = self.top()
            && let Some(surface) = window.wl_surface()
        {
            Self::collect_tree(&surface, origin, &mut draws);
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor_status {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map_or((0, 0).into(), |d| d.lock().unwrap().hotspot)
            });
            Self::collect_tree(surface, self.pointer_location - hotspot.to_f64(), &mut draws);
        }
        draws
    }

    fn redraw(&mut self) -> Result<()> {
        let scale = self.scale() as f32;
        let draws = self.scene();
        let mut placements: Vec<Placement> = draws
            .iter()
            .filter_map(|draw| {
                let texture = &self.textures.get(&draw.surface)?.texture;
                Some(Placement {
                    texture,
                    dst: [
                        draw.location.x as f32 * scale,
                        draw.location.y as f32 * scale,
                        draw.size.0 as f32 * scale,
                        draw.size.1 as f32 * scale,
                    ],
                    src: draw.src,
                })
            })
            .collect();
        if matches!(self.cursor_status, CursorImageStatus::Named(_)) {
            placements.push(Placement {
                texture: &self.cursor,
                dst: [
                    self.pointer_location.x as f32 * scale,
                    self.pointer_location.y as f32 * scale,
                    CURSOR_WIDTH as f32,
                    CURSOR_HEIGHT as f32,
                ],
                src: Placement::FULL,
            });
        }
        let surface = self.renderer.render(BACKGROUND, &placements)?;
        self.framebuffer.present(surface)
    }

    /// Arms one frame at the next refresh boundary if something changed. Called after every
    /// event-loop dispatch: an idle desktop wakes tpd zero times per second.
    pub fn schedule_frame(&mut self) {
        if self.frame_scheduled || !self.needs_redraw {
            return;
        }
        self.frame_scheduled = true;
        let delay = (self.last_frame + self.frame_period).saturating_duration_since(Instant::now());
        let result = self.handle.insert_source(Timer::from_duration(delay), |_, _, tpd| {
            tpd.frame_scheduled = false;
            tpd.last_frame = Instant::now();
            if let Err(error) = tpd.tick() {
                warn!("frame failed: {error:#}");
            }
            TimeoutAction::Drop
        });
        if let Err(error) = result {
            warn!("frame timer: {}", error.error);
            self.frame_scheduled = false;
        }
    }

    fn tick(&mut self) -> Result<()> {
        if self.showing_vm() {
            // The VM's own frame goes on the panel as it is; Wayland clients underneath get no
            // frame callbacks and idle.
            let vm = self.vm.as_mut().expect("showing_vm implies a VM");
            vm.present(&self.framebuffer)?;
            self.needs_redraw = false;
            return Ok(());
        }
        self.redraw()?;
        self.needs_redraw = false;
        if let Some(vm) = &mut self.vm {
            vm.composited();
            // The VM's last surfaces only go back with further swaps.
            self.needs_redraw = vm.holds_surfaces();
        }
        // Clients that committed get their frame callback; idle ones are not woken.
        self.send_frames();
        self.textures
            .retain(|id, _| self.display.object_info(id.clone()).is_ok());
        Ok(())
    }

    /// Frame callbacks for what is shown; windows underneath get none, so their clients idle.
    fn send_frames(&self) {
        let time = self.started.elapsed();
        let output = self.output.clone();
        let throttle = Some(Duration::from_secs(1));
        let primary = |_: &WlSurface, _: &_| Some(output.clone());
        if let Some((window, _)) = self.top() {
            window.send_frame(&self.output, time, throttle, primary);
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor_status {
            send_frames_surface_tree(surface, &self.output, time, throttle, primary);
        }
    }
}

pub fn output_logical_size(output: &Output) -> (i32, i32) {
    let mode = output.current_mode().expect("tpd sets the output mode at startup");
    let scale = output.current_scale().integer_scale();
    (mode.size.w / scale, mode.size.h / scale)
}

const CURSOR_WIDTH: usize = 24;
const CURSOR_HEIGHT: usize = 36;

/// A classic arrow: white with a black outline, premultiplied BGRA, tip at (0, 0).
fn cursor_arrow() -> Vec<u8> {
    let mut pixels = vec![0u8; CURSOR_WIDTH * CURSOR_HEIGHT * 4];
    // Arrow body: rows 0..=26 widen by two pixels every three rows, then a narrow tail.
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
