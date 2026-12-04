//! Wayland protocol handlers: what tpd's two kinds of client need, the greeter and nested
//! Hyprland (aquamarine's Wayland backend): wl_compositor 6, wl_shm, linux-dmabuf, xdg-shell and
//! wl_seat.

use smithay::backend::allocator::Buffer;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, send_surface_state, with_states,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::{delegate_compositor, delegate_dmabuf, delegate_seat, delegate_shm, delegate_xdg_shell};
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
        if let Some(window) = self.window_for_surface(surface) {
            window.on_commit();
            // The first commit is answered with the fullscreen configure.
            let toplevel = window.toplevel().expect("tpd only has Wayland windows");
            if !toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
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
        self.add_window(surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        info!("toplevel {} closed", surface.wl_surface().id());
        self.remove_window(&surface);
    }

    /// Neither the greeter nor nested Hyprland opens popups (Hyprland draws its own): a popup is
    /// never configured or shown.
    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        warn!("popup {} not shown: tpd shows one fullscreen window", surface.wl_surface().id());
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}

    fn reposition_request(&mut self, _surface: PopupSurface, _positioner: PositionerState, _token: u32) {}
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

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.needs_redraw = true;
    }
}

delegate_compositor!(Tpd);
delegate_shm!(Tpd);
delegate_dmabuf!(Tpd);
delegate_xdg_shell!(Tpd);
delegate_seat!(Tpd);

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
