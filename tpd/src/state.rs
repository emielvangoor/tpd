//! Compositor state: outputs, workspaces, focus, input dispatch, keybindings and the scene that
//! is drawn every frame. Protocol handlers live in `handlers.rs`.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, on_commit_buffer_handler};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{LayerSurface, PopupManager, Window, WindowSurfaceType, layer_map_for_output};
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode, ModifiersState, keysyms};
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
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::compositor::{CompositorState, TraversalAction, with_states, with_surface_tree_downward};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState, get_dmabuf};
use smithay::wayland::foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListState};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer, WlrLayerShellState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState, XdgToplevelSurfaceData};
use smithay::wayland::shm::{ShmState, with_buffer_contents};
use smithay::wayland::viewporter::ViewporterState;
use tracing::{info, warn};

use crate::config::Config;
use crate::dmabuf::Mapping;
use crate::input::InputEvent;
use crate::iomfb::Framebuffer;
use crate::layout::{self, Direction, Layout};
use crate::login::Login;
use crate::renderer::{Placement, Renderer, Texture};
use crate::workspace_protocol::WorkspaceProtocol;

const BACKGROUND: [f64; 4] = [0.08, 0.09, 0.11, 1.0];
/// Linux BTN_LEFT; HID button n maps to BTN_LEFT + n - 1 (left, right, middle).
const BTN_LEFT: u32 = 0x110;
pub const WORKSPACES: usize = 9;

/// One virtual desktop: tiled windows in layout order, dialogs floating above them.
#[derive(Default)]
pub struct Workspace {
    pub tiled: Vec<Window>,
    pub floating: Vec<Window>,
    pub focused: Option<Window>,
    pub fullscreen: Option<Window>,
    pub layout: Option<Layout>,
}

impl Workspace {
    fn layout(&self) -> Layout {
        self.layout.unwrap_or(Layout::Dwindle)
    }

    fn contains(&self, window: &Window) -> bool {
        self.tiled.contains(window) || self.floating.contains(window)
    }

    fn remove(&mut self, window: &Window) {
        self.tiled.retain(|w| w != window);
        self.floating.retain(|w| w != window);
        if self.fullscreen.as_ref() == Some(window) {
            self.fullscreen = None;
        }
        if self.focused.as_ref() == Some(window) {
            self.focused = self.tiled.last().or(self.floating.last()).cloned();
        }
    }
}

/// Compositor actions bound to keys.
#[derive(Debug, Clone)]
enum Action {
    Spawn(String),
    Close,
    Workspace(usize),
    MoveToWorkspace(usize),
    Focus(Direction),
    Swap(Direction),
    ToggleLayout,
    Fullscreen,
    Logout,
}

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
    _xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    _dmabuf_global: DmabufGlobal,
    pub seat_state: SeatState<Tpd>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub foreign_toplevel_state: ForeignToplevelListState,
    _output_manager_state: OutputManagerState,
    _viewporter_state: ViewporterState,
    _cursor_shape_state: CursorShapeManagerState,
    pub workspace_protocol: WorkspaceProtocol,

    /// Keeps the wl_seat global alive; input goes through `keyboard` and `pointer`.
    _seat: Seat<Tpd>,
    keyboard: KeyboardHandle<Tpd>,
    pointer: PointerHandle<Tpd>,
    pub output: Output,
    framebuffer: Framebuffer,
    renderer: Renderer,

    pub workspaces: Vec<Workspace>,
    pub active: usize,
    /// Toplevels created but not yet committed: tiled or floating is decided on the first commit.
    pub pending_windows: Vec<Window>,
    pub popups: PopupManager,
    /// Keyboard focus given to an on-demand layer surface by clicking it.
    layer_focus: Option<WlSurface>,
    pub foreign_toplevels: HashMap<ObjectId, ForeignToplevelHandle>,

    textures: HashMap<ObjectId, SurfaceTexture>,
    /// DMABUFs mapped by their wl_buffer, unmapped when the buffer is destroyed.
    pub dmabuf_mappings: HashMap<ObjectId, Mapping>,
    pointer_location: Point<f64, Logical>,
    /// HID buttons currently down; devices may report a button in several elements.
    pressed_buttons: HashSet<u32>,
    /// Keys whose press was a binding: their release is swallowed too.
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
        output.create_global::<Tpd>(&display);

        let cursor = renderer.upload_rgba(&cursor_arrow(), CURSOR_WIDTH, CURSOR_HEIGHT)?;
        let (dmabuf_state, dmabuf_global) = crate::dmabuf::create_global(&display)?;
        let logical = output_logical_size(&output);
        let pointer_location = ((logical.0 / 2) as f64, (logical.1 / 2) as f64).into();
        Ok(Self {
            compositor_state: CompositorState::new_v6::<Tpd>(&display),
            xdg_shell_state: XdgShellState::new::<Tpd>(&display),
            _xdg_decoration_state: XdgDecorationState::new::<Tpd>(&display),
            layer_shell_state: WlrLayerShellState::new::<Tpd>(&display),
            shm_state: ShmState::new::<Tpd>(&display, []),
            dmabuf_state,
            _dmabuf_global: dmabuf_global,
            data_device_state: DataDeviceState::new::<Tpd>(&display),
            primary_selection_state: PrimarySelectionState::new::<Tpd>(&display),
            foreign_toplevel_state: ForeignToplevelListState::new::<Tpd>(&display),
            _output_manager_state: OutputManagerState::new_with_xdg_output::<Tpd>(&display),
            _viewporter_state: ViewporterState::new::<Tpd>(&display),
            _cursor_shape_state: CursorShapeManagerState::new::<Tpd>(&display),
            workspace_protocol: WorkspaceProtocol::new(&display),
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
            workspaces: (0..WORKSPACES).map(|_| Workspace::default()).collect(),
            active: 0,
            pending_windows: Vec::new(),
            popups: PopupManager::default(),
            layer_focus: None,
            foreign_toplevels: HashMap::new(),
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

    pub fn workspace(&self) -> &Workspace {
        &self.workspaces[self.active]
    }

    // MARK: layout

    /// The area windows tile in: the output minus exclusive layer-shell zones (bars).
    fn tiling_area(&self) -> Rectangle<i32, Logical> {
        layer_map_for_output(&self.output).non_exclusive_zone()
    }

    fn output_rect(&self) -> Rectangle<i32, Logical> {
        let (w, h) = output_logical_size(&self.output);
        Rectangle::new((0, 0).into(), (w, h).into())
    }

    /// Where each window of `workspace` goes: tiles (or the fullscreen window) then floating
    /// windows centered, in drawing order.
    fn arrangement(&self, workspace: &Workspace) -> Vec<(Window, Rectangle<i32, Logical>)> {
        if let Some(fullscreen) = &workspace.fullscreen {
            return vec![(fullscreen.clone(), self.output_rect())];
        }
        let area = self.tiling_area();
        let tiles = layout::tile(workspace.layout(), area, workspace.tiled.len(), self.config.gaps);
        let mut placed: Vec<_> = workspace.tiled.iter().cloned().zip(tiles).collect();
        for window in &workspace.floating {
            let size = window.geometry().size;
            let loc = (
                area.loc.x + (area.size.w - size.w) / 2,
                area.loc.y + (area.size.h - size.h) / 2,
            );
            placed.push((window.clone(), Rectangle::new(loc.into(), size)));
        }
        placed
    }

    /// Sends every tiled or fullscreen window its size.
    pub fn relayout(&mut self) {
        for index in 0..self.workspaces.len() {
            let workspace = &self.workspaces[index];
            let placed = self.arrangement(workspace);
            for (window, rect) in placed {
                if workspace.floating.contains(&window) {
                    continue;
                }
                let toplevel = window.toplevel().expect("tpd only has Wayland windows");
                let fullscreen = workspace.fullscreen.as_ref() == Some(&window);
                toplevel.with_pending_state(|state| {
                    state.size = Some(rect.size);
                    for tiled in [
                        xdg_toplevel::State::TiledLeft,
                        xdg_toplevel::State::TiledRight,
                        xdg_toplevel::State::TiledTop,
                        xdg_toplevel::State::TiledBottom,
                    ] {
                        state.states.set(tiled);
                    }
                    if fullscreen {
                        state.states.set(xdg_toplevel::State::Fullscreen);
                    } else {
                        state.states.unset(xdg_toplevel::State::Fullscreen);
                    }
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
        }
        self.publish_workspaces();
        self.needs_redraw = true;
    }

    pub fn switch_workspace(&mut self, index: usize) {
        self.active = index;
        self.relayout();
        self.refresh_focus();
    }

    // MARK: windows

    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.workspaces
            .iter()
            .flat_map(|workspace| workspace.tiled.iter().chain(&workspace.floating))
            .chain(&self.pending_windows)
            .find(|window| window.wl_surface().as_deref() == Some(surface))
            .cloned()
    }

    /// A first commit decided the window's place: dialogs (toplevels with a parent) float.
    pub fn place_new_window(&mut self, window: Window) {
        let toplevel = window.toplevel().expect("tpd only has Wayland windows").clone();
        let workspace = &mut self.workspaces[self.active];
        if toplevel.parent().is_some() {
            workspace.floating.push(window.clone());
        } else {
            workspace.tiled.push(window.clone());
        }
        workspace.focused = Some(window.clone());
        self.relayout();
        toplevel.send_configure();
        self.publish_foreign_toplevel(&toplevel);
        self.refresh_focus();
    }

    pub fn remove_window(&mut self, toplevel: &ToplevelSurface) {
        self.pending_windows
            .retain(|window| window.toplevel() != Some(toplevel));
        if let Some(window) = self.window_for_surface(toplevel.wl_surface()) {
            for workspace in &mut self.workspaces {
                workspace.remove(&window);
            }
        }
        if let Some(handle) = self.foreign_toplevels.remove(&toplevel.wl_surface().id()) {
            handle.send_closed();
            self.foreign_toplevel_state.remove_toplevel(&handle);
        }
        self.relayout();
        self.refresh_focus();
    }

    fn publish_foreign_toplevel(&mut self, toplevel: &ToplevelSurface) {
        let (title, app_id) = toplevel_title_and_app_id(toplevel);
        let handle = self.foreign_toplevel_state.new_toplevel::<Tpd>(title, app_id);
        self.foreign_toplevels.insert(toplevel.wl_surface().id(), handle);
    }

    pub fn update_foreign_toplevel(&mut self, toplevel: &ToplevelSurface) {
        if let Some(handle) = self.foreign_toplevels.get(&toplevel.wl_surface().id()) {
            let (title, app_id) = toplevel_title_and_app_id(toplevel);
            handle.send_title(&title);
            handle.send_app_id(&app_id);
            handle.send_done();
        }
    }

    pub fn toggle_fullscreen(&mut self, window: &Window) {
        let Some(workspace) = self.workspaces.iter_mut().find(|workspace| workspace.contains(window)) else {
            return;
        };
        workspace.fullscreen = if workspace.fullscreen.as_ref() == Some(window) {
            None
        } else {
            Some(window.clone())
        };
        self.relayout();
    }

    // MARK: focus

    /// The surface that should have keyboard focus: an exclusive layer (launcher, lock screen),
    /// else a clicked on-demand layer, else the active workspace's focused window.
    pub fn refresh_focus(&mut self) {
        let exclusive = {
            let map = layer_map_for_output(&self.output);
            [WlrLayer::Overlay, WlrLayer::Top].into_iter().find_map(|layer| {
                map.layers_on(layer)
                    .find(|surface| surface.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive)
                    .map(|surface| surface.wl_surface().clone())
            })
        };
        if self.layer_focus.as_ref().is_some_and(|surface| !surface.is_alive()) {
            self.layer_focus = None;
        }
        let window = self
            .workspace()
            .focused
            .as_ref()
            .and_then(|window| window.wl_surface().map(|s| s.into_owned()));
        let target = exclusive.or_else(|| self.layer_focus.clone()).or(window);
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != target {
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
        self.needs_redraw = true;
    }

    // MARK: hit testing

    /// The surface under `point` (logical) and its origin.
    fn surface_under(&self, point: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        // `arrangement` locks the layer map itself: compute it before taking the lock.
        let arrangement = self.arrangement(self.workspace());
        let map = layer_map_for_output(&self.output);
        let layer_hit = |layer: WlrLayer| {
            let surface = map.layer_under(layer, point)?;
            let geometry = map.layer_geometry(surface)?;
            surface
                .surface_under(point - geometry.loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(surface, loc)| (surface, (loc + geometry.loc).to_f64()))
        };
        if let Some(hit) = layer_hit(WlrLayer::Overlay).or_else(|| layer_hit(WlrLayer::Top)) {
            return Some(hit);
        }
        for (window, rect) in arrangement.into_iter().rev() {
            let origin = rect.loc - window.geometry().loc;
            if let Some((surface, loc)) = window.surface_under(point - origin.to_f64(), WindowSurfaceType::ALL) {
                return Some((surface, (loc + origin).to_f64()));
            }
        }
        layer_hit(WlrLayer::Bottom).or_else(|| layer_hit(WlrLayer::Background))
    }

    fn layer_at(&self, surface: &WlSurface) -> Option<LayerSurface> {
        layer_map_for_output(&self.output)
            .layer_for_surface(surface, WindowSurfaceType::ALL)
            .cloned()
    }

    // MARK: input

    pub fn handle_input(&mut self, event: InputEvent) {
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
                if pressed {
                    self.focus_under_pointer();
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

    /// Click-to-focus: windows become the focused window, on-demand layers take the keyboard.
    fn focus_under_pointer(&mut self) {
        let Some((surface, _)) = self.surface_under(self.pointer_location) else {
            return;
        };
        if let Some(layer) = self.layer_at(&surface) {
            if layer.cached_state().keyboard_interactivity != KeyboardInteractivity::None {
                self.layer_focus = Some(layer.wl_surface().clone());
            }
        } else {
            self.layer_focus = None;
            let root = root_surface(&surface);
            let window = self.window_for_surface(&root).or_else(|| {
                // A popup: focus the window that owns it.
                self.popups
                    .find_popup(&root)
                    .and_then(|popup| smithay::desktop::find_popup_root_surface(&popup).ok())
                    .and_then(|owner| self.window_for_surface(&owner))
            });
            if let Some(window) = window {
                self.workspaces[self.active].focused = Some(window);
            }
        }
        self.refresh_focus();
    }

    fn move_pointer(&mut self, location: Point<f64, Logical>, serial: Serial, time: u32) {
        self.pointer_location = location;
        let focus = self.surface_under(location);
        let pointer = self.pointer.clone();
        pointer.motion(self, focus, &MotionEvent { location, serial, time });
        pointer.frame(self);
        self.needs_redraw = true;
    }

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
        let action = keyboard.input(
            self,
            Keycode::new(code + 8),
            state,
            serial,
            time,
            |tpd, modifiers, keysym| {
                if !pressed {
                    return FilterResult::Forward;
                }
                let raw = keysym.raw_syms().first().map_or(0, |sym| sym.raw());
                match tpd.binding(modifiers, raw) {
                    Some(action) => FilterResult::Intercept(action),
                    None => FilterResult::Forward,
                }
            },
        );
        if let Some(action) = action {
            self.intercepted_keys.insert(code);
            self.perform(action);
        }
    }

    /// The default bindings (Super = Command on Mac keyboards).
    fn binding(&self, modifiers: &ModifiersState, keysym: u32) -> Option<Action> {
        if !modifiers.logo || modifiers.ctrl || modifiers.alt {
            return None;
        }
        let shift = modifiers.shift;
        let direction = match keysym {
            keysyms::KEY_h | keysyms::KEY_Left => Some(Direction::Left),
            keysyms::KEY_l | keysyms::KEY_Right => Some(Direction::Right),
            keysyms::KEY_k | keysyms::KEY_Up => Some(Direction::Up),
            keysyms::KEY_j | keysyms::KEY_Down => Some(Direction::Down),
            _ => None,
        };
        if let Some(direction) = direction {
            return Some(if shift {
                Action::Swap(direction)
            } else {
                Action::Focus(direction)
            });
        }
        if (keysyms::KEY_1..=keysyms::KEY_9).contains(&keysym) {
            let index = (keysym - keysyms::KEY_1) as usize;
            return Some(if shift {
                Action::MoveToWorkspace(index)
            } else {
                Action::Workspace(index)
            });
        }
        Some(match (keysym, shift) {
            (keysyms::KEY_Return, false) => Action::Spawn(self.config.terminal.clone()),
            (keysyms::KEY_d, false) => Action::Spawn(self.config.launcher.clone()),
            (keysyms::KEY_q, false) => Action::Close,
            (keysyms::KEY_m, false) => Action::ToggleLayout,
            (keysyms::KEY_f, false) => Action::Fullscreen,
            (keysyms::KEY_e, true) => Action::Logout,
            _ => return None,
        })
    }

    fn perform(&mut self, action: Action) {
        info!("action: {action:?}");
        match action {
            Action::Spawn(command) => self.spawn(&command),
            Action::Close => {
                if let Some(toplevel) = self.workspace().focused.as_ref().and_then(|w| w.toplevel().cloned()) {
                    toplevel.send_close();
                }
            }
            Action::Workspace(index) => self.switch_workspace(index),
            Action::MoveToWorkspace(index) => {
                if index == self.active {
                    return;
                }
                let Some(window) = self.workspace().focused.clone() else {
                    return;
                };
                let floating = self.workspace().floating.contains(&window);
                self.workspaces[self.active].remove(&window);
                let target = &mut self.workspaces[index];
                if floating {
                    target.floating.push(window.clone());
                } else {
                    target.tiled.push(window.clone());
                }
                target.focused = Some(window);
                self.relayout();
                self.refresh_focus();
            }
            Action::Focus(direction) => {
                if let Some(target) = self.neighbour(direction) {
                    self.workspaces[self.active].focused = Some(self.workspace().tiled[target].clone());
                    self.refresh_focus();
                }
            }
            Action::Swap(direction) => {
                if let (Some(from), Some(to)) = (self.focused_tile(), self.neighbour(direction)) {
                    self.workspaces[self.active].tiled.swap(from, to);
                    self.relayout();
                }
            }
            Action::ToggleLayout => {
                let workspace = &mut self.workspaces[self.active];
                workspace.layout = Some(if workspace.layout() == Layout::Dwindle {
                    Layout::Master
                } else {
                    Layout::Dwindle
                });
                self.relayout();
            }
            Action::Fullscreen => {
                if let Some(window) = self.workspace().focused.clone() {
                    self.toggle_fullscreen(&window);
                }
            }
            Action::Logout => self.logout(),
        }
    }

    fn focused_tile(&self) -> Option<usize> {
        let workspace = self.workspace();
        workspace
            .focused
            .as_ref()
            .and_then(|focused| workspace.tiled.iter().position(|w| w == focused))
    }

    fn neighbour(&self, direction: Direction) -> Option<usize> {
        let workspace = self.workspace();
        let tiles = layout::tile(
            workspace.layout(),
            self.tiling_area(),
            workspace.tiled.len(),
            self.config.gaps,
        );
        layout::neighbour(&tiles, self.focused_tile()?, direction)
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

    /// Popups of `root` drawn relative to `origin` (the root's surface origin).
    fn collect_popups(
        &self,
        root: &WlSurface,
        origin: Point<f64, Logical>,
        geometry_offset: Point<i32, Logical>,
        out: &mut Vec<Draw>,
    ) {
        for (popup, offset) in PopupManager::popups_for_surface(root) {
            let location = origin + (geometry_offset + offset - popup.geometry().loc).to_f64();
            Self::collect_tree(popup.wl_surface(), location, out);
        }
    }

    fn scene(&self) -> Vec<Draw> {
        let mut draws = Vec::new();
        // `arrangement` locks the layer map itself: compute it before taking the lock.
        let arrangement = self.arrangement(self.workspace());
        let map = layer_map_for_output(&self.output);
        let layers = |layer: WlrLayer, draws: &mut Vec<Draw>| {
            for surface in map.layers_on(layer).rev() {
                let Some(geometry) = map.layer_geometry(surface) else {
                    continue;
                };
                let origin = geometry.loc.to_f64();
                Self::collect_tree(surface.wl_surface(), origin, draws);
                self.collect_popups(surface.wl_surface(), origin, (0, 0).into(), draws);
            }
        };
        layers(WlrLayer::Background, &mut draws);
        layers(WlrLayer::Bottom, &mut draws);
        for (window, rect) in arrangement {
            let Some(surface) = window.wl_surface() else { continue };
            let geometry = window.geometry().loc;
            let origin = (rect.loc - geometry).to_f64();
            Self::collect_tree(&surface, origin, &mut draws);
            self.collect_popups(&surface, origin, geometry, &mut draws);
        }
        if self.workspace().fullscreen.is_none() {
            layers(WlrLayer::Top, &mut draws);
        }
        layers(WlrLayer::Overlay, &mut draws);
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
        self.redraw()?;
        self.needs_redraw = false;
        // Clients that committed get their frame callback; idle ones are not woken.
        self.send_frames();
        self.popups.cleanup();
        self.textures
            .retain(|id, _| self.display.object_info(id.clone()).is_ok());
        Ok(())
    }

    /// Frame callbacks for everything visible; hidden workspaces get none, so their clients idle.
    fn send_frames(&self) {
        let time = self.started.elapsed();
        let output = self.output.clone();
        let throttle = Some(Duration::from_secs(1));
        let primary = |_: &WlSurface, _: &_| Some(output.clone());
        for (window, _) in self.arrangement(self.workspace()) {
            window.send_frame(&self.output, time, throttle, primary);
            if let Some(surface) = window.wl_surface() {
                for (popup, _) in PopupManager::popups_for_surface(&surface) {
                    send_frames_surface_tree(popup.wl_surface(), &self.output, time, throttle, primary);
                }
            }
        }
        let map = layer_map_for_output(&self.output);
        for layer in map.layers() {
            layer.send_frame(&self.output, time, throttle, primary);
            for (popup, _) in PopupManager::popups_for_surface(layer.wl_surface()) {
                send_frames_surface_tree(popup.wl_surface(), &self.output, time, throttle, primary);
            }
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

fn toplevel_title_and_app_id(toplevel: &ToplevelSurface) -> (String, String) {
    with_states(toplevel.wl_surface(), |states| {
        let data = states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .expect("toplevel role data")
            .lock()
            .unwrap();
        (
            data.title.clone().unwrap_or_default(),
            data.app_id.clone().unwrap_or_default(),
        )
    })
}

/// The top of a subsurface tree.
pub fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
        root = parent;
    }
    root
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
