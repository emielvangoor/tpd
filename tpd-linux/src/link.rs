//! The VM's display and input as a client of a display server (tpd, or `tpd-linux view`): the
//! protocol of the tpd-display crate over XPC.
//!
//! The server owns the display's surfaces and the input devices' source; this side configures the
//! VM with a display of the size the server offers (display.rs draws into the surfaces) and the
//! virtio-input devices that the server's events feed (input.rs).

use std::sync::{Arc, OnceLock};

use anyhow::Result;
use tpd_display::{Client, ClientEvent, Display, DisplayConfig};

use crate::display::{self, Ownership};
use crate::input::Devices;
use crate::krun::Vm;

/// A connection to the display server that is not yet part of a VM.
pub struct Link {
    client: Client,
    offer: Display,
    ownership: Arc<Ownership>,
    devices: Arc<OnceLock<Devices>>,
}

impl Link {
    /// Connects to the server's launchd Mach service and takes its surfaces. Events may arrive
    /// from then on: surfaces returned are noted, input waits for the devices `attach` adds (the
    /// VM is not running before), and the server going away ends the process, as a VM with no
    /// display left has nothing to show.
    pub fn connect(service: &str) -> Result<Self> {
        let ownership = Arc::new(Ownership::new());
        let devices: Arc<OnceLock<Devices>> = Arc::default();
        let (client, offer) = Client::connect(service, {
            let (ownership, devices) = (ownership.clone(), devices.clone());
            move |event| match event {
                ClientEvent::Release(surface) => ownership.release(surface),
                ClientEvent::Input(events) => {
                    if let Some(devices) = devices.get() {
                        devices.dispatch(&events);
                    }
                }
                ClientEvent::Closed => {
                    eprintln!("tpd-linux: the display server is gone");
                    std::process::exit(0);
                }
            }
        })?;
        Ok(Self {
            client,
            offer,
            ownership,
            devices,
        })
    }

    /// Gives `vm` the server's display, drawn into the server's surfaces, and its input devices.
    pub fn attach(self, vm: &Vm) -> Result<()> {
        let DisplayConfig { width, height, dpi } = self.offer.config;
        let backend = display::backend(self.client, &self.offer.surfaces, self.ownership, width, height)?;
        vm.display(width, height, dpi, &backend)?;
        let devices = Devices::register(vm, width, height)?;
        assert!(self.devices.set(devices).is_ok(), "a link is attached once");
        Ok(())
    }
}
