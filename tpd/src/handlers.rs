//! Wayland protocol handlers: what Linux clients (toolkits, bars, launchers, notification
//! daemons, terminals) expect a compositor to offer.

use smithay::backend::allocator::Buffer;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::desktop::{
    LayerSurface, PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window, WindowSurfaceType,
    find_popup_root_surface, layer_map_for_output,
};
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, send_surface_state, with_states,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::shell::wlr_layer::{
    Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::tablet_manager::TabletSeatHandler;
use smithay::{
    delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_dmabuf, delegate_foreign_toplevel_list,
    delegate_layer_shell, delegate_output, delegate_primary_selection, delegate_seat, delegate_shm,
    delegate_viewporter, delegate_xdg_decoration, delegate_xdg_shell,
};
use tracing::{info, warn};

use crate::state::Tpd;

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

    /// wl_compositor 6: clients take their buffer scale from the surface, not the output.
    fn new_surface(&mut self, surface: &WlSurface) {
        let scale = self.output.current_scale().integer_scale();
        with_states(surface, |data| send_surface_state(surface, data, scale, Transform::Normal));
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.import_surface(surface);
        self.popups.commit(surface);

        // A toplevel's first commit: configure it and give it its place.
        if let Some(index) = self
            .pending_windows
            .iter()
            .position(|window| window.wl_surface().as_deref() == Some(surface))
        {
            let window = self.pending_windows.remove(index);
            self.place_new_window(window);
            return;
        }
        if let Some(window) = self.window_for_surface(surface) {
            window.on_commit();
            self.needs_redraw = true;
            return;
        }

        // Layer surfaces: arrange on every commit (size, anchors and exclusive zones may change).
        let is_layer = layer_map_for_output(&self.output)
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some();
        if is_layer {
            let changed = layer_map_for_output(&self.output).arrange();
            let initial = with_states(surface, |states| {
                !states
                    .data_map
                    .get::<LayerSurfaceData>()
                    .expect("layer role data")
                    .lock()
                    .unwrap()
                    .initial_configure_sent
            });
            if initial {
                let map = layer_map_for_output(&self.output);
                let layer = map
                    .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                    .expect("checked above");
                layer.layer_surface().send_configure();
            }
            if changed {
                self.relayout();
            }
            self.refresh_focus();
            self.needs_redraw = true;
            return;
        }

        // An xdg popup's first commit.
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
            && let Err(error) = popup.send_configure()
        {
            warn!("popup configure: {error}");
        }
        self.needs_redraw = true;
    }
}

impl BufferHandler for Tpd {
    fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        self.dmabuf_mappings.remove(&buffer.id());
    }
}

impl DmabufHandler for Tpd {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if crate::dmabuf::supported(&dmabuf) {
            let _ = notifier.successful::<Tpd>();
        } else {
            warn!("DMABUF {:?} refused", dmabuf.format());
            notifier.failed();
        }
    }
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
        self.pending_windows.push(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        info!("toplevel {} closed", surface.wl_surface().id());
        self.remove_window(&surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        surface.with_pending_state(|state| state.geometry = positioner.get_geometry());
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            warn!("popup: {error}");
        }
    }

    /// Menus: keyboard and pointer go to the popup chain until a click outside its client
    /// dismisses it (popup_done). A grab requested while another one is active is refused by
    /// dismissing the new chain, as xdg-shell requires.
    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Tpd>::from_resource(&seat) else {
            return;
        };
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else {
            return;
        };
        let previous = grab.previous_serial().unwrap_or_else(|| grab.serial());
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed() && !(keyboard.has_grab(serial) || keyboard.has_grab(previous)) {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed() && !(pointer.has_grab(serial) || pointer.has_grab(previous)) {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        if let Some(window) = self.window_for_surface(surface.wl_surface())
            && self.workspace().fullscreen.as_ref() != Some(&window)
        {
            self.toggle_fullscreen(&window);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for_surface(surface.wl_surface())
            && self.workspace().fullscreen.as_ref() == Some(&window)
        {
            self.toggle_fullscreen(&window);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.update_foreign_toplevel(&surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.update_foreign_toplevel(&surface);
    }
}

/// Tiled windows get no client-side title bars or shadows.
impl XdgDecorationHandler for Tpd {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.request_mode(toplevel, DecorationMode::ServerSide);
    }
}

impl WlrLayerShellHandler for Tpd {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        _output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        info!("new layer surface {namespace:?} on {layer:?}");
        let mut map = layer_map_for_output(&self.output);
        if let Err(error) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            warn!("layer surface: {error}");
        }
    }

    fn new_popup(&mut self, _parent: WlrLayerSurface, popup: PopupSurface) {
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(popup)) {
            warn!("layer popup: {error}");
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        {
            let mut map = layer_map_for_output(&self.output);
            let layer = map.layers().find(|layer| layer.layer_surface() == &surface).cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
        self.relayout();
        self.refresh_focus();
    }
}

impl SeatHandler for Tpd {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Tpd> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        info!(
            "keyboard focus: {}",
            focused.map_or("none".into(), |surface| surface.id().to_string())
        );
        // Clipboard offers go to the focused client.
        let client = focused.and_then(|surface| self.display.get_client(surface.id()).ok());
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.needs_redraw = true;
    }
}

impl TabletSeatHandler for Tpd {}

impl SelectionHandler for Tpd {
    type SelectionUserData = ();
}

impl DataDeviceHandler for Tpd {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Tpd {}
impl ServerDndGrabHandler for Tpd {}

impl PrimarySelectionHandler for Tpd {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl OutputHandler for Tpd {
    fn output_bound(&mut self, _output: smithay::output::Output, wl_output: WlOutput) {
        self.workspace_output_bound(&wl_output);
    }
}

impl ForeignToplevelListHandler for Tpd {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_state
    }
}

delegate_compositor!(Tpd);
delegate_shm!(Tpd);
delegate_dmabuf!(Tpd);
delegate_xdg_shell!(Tpd);
delegate_xdg_decoration!(Tpd);
delegate_layer_shell!(Tpd);
delegate_seat!(Tpd);
delegate_data_device!(Tpd);
delegate_primary_selection!(Tpd);
delegate_output!(Tpd);
delegate_viewporter!(Tpd);
delegate_cursor_shape!(Tpd);
delegate_foreign_toplevel_list!(Tpd);

#[derive(Default)]
pub struct ClientState {
    pub compositor: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, id: ClientId) {
        info!("client {id:?} connected");
    }

    fn disconnected(&self, id: ClientId, reason: DisconnectReason) {
        info!("client {id:?} disconnected: {reason:?}");
    }
}
