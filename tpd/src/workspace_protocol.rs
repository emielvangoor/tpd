//! ext-workspace-v1: publishes tpd's workspaces to bars (waybar's `ext/workspaces` module) and
//! lets them switch workspace. One group on tpd's output; a workspace is listed while it is
//! active or has windows. Activation is the only capability; requests take effect on `commit`.

use smithay::reexports::wayland_protocols::ext::workspace::v1::server::ext_workspace_group_handle_v1::{
    self, ExtWorkspaceGroupHandleV1, GroupCapabilities,
};
use smithay::reexports::wayland_protocols::ext::workspace::v1::server::ext_workspace_handle_v1::{
    self, ExtWorkspaceHandleV1, State, WorkspaceCapabilities,
};
use smithay::reexports::wayland_protocols::ext::workspace::v1::server::ext_workspace_manager_v1::{
    self, ExtWorkspaceManagerV1,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::state::Tpd;

/// The workspaces bars see, in order: (index, active).
pub fn listed(occupied: impl Iterator<Item = bool>, active: usize) -> Vec<(usize, bool)> {
    occupied
        .enumerate()
        .filter(|&(index, occupied)| occupied || index == active)
        .map(|(index, _)| (index, index == active))
        .collect()
}

/// One bound manager and the handles it was sent.
struct Instance {
    manager: ExtWorkspaceManagerV1,
    group: ExtWorkspaceGroupHandleV1,
    /// (workspace index, handle, active as last sent)
    workspaces: Vec<(usize, ExtWorkspaceHandleV1, bool)>,
    /// Workspace to activate on the next commit.
    pending: Option<usize>,
}

impl Instance {
    /// Sends the differences between what this client knows and `listed`, then `done`.
    fn sync(&mut self, display: &DisplayHandle, listed: &[(usize, bool)]) {
        let mut changed = false;
        self.workspaces.retain(|(index, handle, _)| {
            let keep = listed.iter().any(|(listed, _)| listed == index);
            if !keep {
                self.group.workspace_leave(handle);
                handle.removed();
                changed = true;
            }
            keep
        });
        for &(index, active) in listed {
            if let Some((_, handle, sent)) = self.workspaces.iter_mut().find(|(known, ..)| *known == index) {
                if *sent != active {
                    handle.state(state(active));
                    *sent = active;
                    changed = true;
                }
                continue;
            }
            let Some(client) = self.manager.client() else {
                return;
            };
            let Ok(handle) =
                client.create_resource::<ExtWorkspaceHandleV1, usize, Tpd>(display, self.manager.version(), index)
            else {
                return;
            };
            self.manager.workspace(&handle);
            let name = (index + 1).to_string();
            handle.id(name.clone());
            handle.name(name);
            handle.coordinates((index as u32).to_ne_bytes().to_vec());
            handle.state(state(active));
            handle.capabilities(WorkspaceCapabilities::Activate);
            self.group.workspace_enter(&handle);
            self.workspaces.push((index, handle, active));
            changed = true;
        }
        if changed {
            self.manager.done();
        }
    }
}

fn state(active: bool) -> State {
    if active { State::Active } else { State::empty() }
}

#[derive(Default)]
pub struct WorkspaceProtocol {
    instances: Vec<Instance>,
}

impl WorkspaceProtocol {
    pub fn new(display: &DisplayHandle) -> Self {
        display.create_global::<Tpd, ExtWorkspaceManagerV1, ()>(1, ());
        Self::default()
    }
}

impl Tpd {
    fn listed_workspaces(&self) -> Vec<(usize, bool)> {
        listed(
            self.workspaces
                .iter()
                .map(|w| !w.tiled.is_empty() || !w.floating.is_empty()),
            self.active,
        )
    }

    /// Brings every bound manager in line with the workspaces; runs after every layout change.
    pub fn publish_workspaces(&mut self) {
        let listed = self.listed_workspaces();
        for instance in &mut self.workspace_protocol.instances {
            instance.sync(&self.display, &listed);
        }
    }

    /// A client bound wl_output after the workspace manager: its group enters the output now.
    pub fn workspace_output_bound(&mut self, wl_output: &WlOutput) {
        for instance in &self.workspace_protocol.instances {
            if instance.manager.client() == wl_output.client() {
                instance.group.output_enter(wl_output);
                instance.manager.done();
            }
        }
    }
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for Tpd {
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let Ok(group) = client.create_resource::<ExtWorkspaceGroupHandleV1, (), Tpd>(display, manager.version(), ())
        else {
            return;
        };
        manager.workspace_group(&group);
        group.capabilities(GroupCapabilities::empty());
        for output in state.output.client_outputs(client) {
            group.output_enter(&output);
        }
        let mut instance = Instance {
            manager,
            group,
            workspaces: Vec::new(),
            pending: None,
        };
        // The active workspace is always listed, so this sends `done`.
        instance.sync(display, &state.listed_workspaces());
        state.workspace_protocol.instances.push(instance);
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for Tpd {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                let pending = state
                    .workspace_protocol
                    .instances
                    .iter_mut()
                    .find(|instance| &instance.manager == manager)
                    .and_then(|instance| instance.pending.take());
                if let Some(index) = pending {
                    state.switch_workspace(index);
                }
            }
            ext_workspace_manager_v1::Request::Stop => {
                manager.finished();
                state
                    .workspace_protocol
                    .instances
                    .retain(|instance| &instance.manager != manager);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        manager: &ExtWorkspaceManagerV1,
        _: &(),
    ) {
        state
            .workspace_protocol
            .instances
            .retain(|instance| &instance.manager != manager);
    }
}

impl Dispatch<ExtWorkspaceHandleV1, usize> for Tpd {
    fn request(
        state: &mut Self,
        _: &Client,
        handle: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        index: &usize,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Only activation is advertised; deactivate, assign and remove are not capabilities.
        if let ext_workspace_handle_v1::Request::Activate = request
            && let Some(instance) = state
                .workspace_protocol
                .instances
                .iter_mut()
                .find(|instance| instance.workspaces.iter().any(|(_, known, _)| known == handle))
        {
            instance.pending = Some(*index);
        }
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for Tpd {
    /// create_workspace is not a capability; destroy needs no bookkeeping.
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtWorkspaceGroupHandleV1,
        _: ext_workspace_group_handle_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::listed;

    #[test]
    fn lists_occupied_and_active_workspaces_in_order() {
        let occupied = [false, true, false, false, true, false, false, false, false];
        assert_eq!(listed(occupied.into_iter(), 2), vec![(1, false), (2, true), (4, false)]);
    }

    #[test]
    fn an_empty_desktop_lists_only_the_active_workspace() {
        assert_eq!(listed([false; 9].into_iter(), 0), vec![(0, true)]);
    }
}
