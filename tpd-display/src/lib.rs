//! The display protocol between the Linux VM runner (tpd-linux, the client) and whoever shows its
//! display (tpd, or tpd-linux's test viewer: the server), over XPC.
//!
//! The server owns a launchd Mach service (`MachServices` in its job) and SURFACES display-sized
//! BGRA IOSurfaces. A client asks for them (`hello`); from then on it draws each guest scanout
//! into a surface it holds and hands the surface over (`frame`), and the server hands surfaces
//! back once it no longer shows them (`release`). Input travels the other way as evdev events
//! for the VM's virtio-input devices (`input`). One client at a time: a new `hello` replaces the
//! previous client, which is disconnected. Only clients running as the uid the server names are
//! accepted (tpd runs as root, the VM as the user who owns its image).
//!
//! IOSurfaces cross the process boundary as XPC objects; the pixels never leave the GPU.

mod xpc;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
use objc2_io_surface::{
    IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow, kIOSurfaceHeight, kIOSurfacePixelFormat,
    kIOSurfaceWidth,
};

use crate::xpc::{Connection, Dictionary, Event, Object};

/// Surfaces per display: one shown, one queued, one being drawn.
pub const SURFACES: usize = 3;

/// The display the server offers: its size in pixels and its density, for the guest's EDID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayConfig {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

/// The VM's virtio-input devices.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Keyboard = 0,
    /// An absolute pointer (a window's coordinates).
    Pointer = 1,
    /// A relative pointer with a wheel (mice and trackpads through IOHID).
    Mouse = 2,
}

/// One evdev event (`type`, `code`, `value`) for a device; a batch ends with EV_SYN/SYN_REPORT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub device: Device,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// device (1) + kind (2) + code (2) + value (4), little-endian.
const EVENT_BYTES: usize = 9;

fn pack(events: &[InputEvent]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(events.len() * EVENT_BYTES);
    for event in events {
        bytes.push(event.device as u8);
        bytes.extend_from_slice(&event.kind.to_le_bytes());
        bytes.extend_from_slice(&event.code.to_le_bytes());
        bytes.extend_from_slice(&event.value.to_le_bytes());
    }
    bytes
}

fn unpack(bytes: &[u8]) -> Result<Vec<InputEvent>> {
    ensure!(bytes.len().is_multiple_of(EVENT_BYTES), "input of {} bytes", bytes.len());
    bytes
        .as_chunks::<EVENT_BYTES>()
        .0
        .iter()
        .map(|event| {
            let device = match event[0] {
                0 => Device::Keyboard,
                1 => Device::Pointer,
                2 => Device::Mouse,
                other => bail!("unknown input device {other}"),
            };
            Ok(InputEvent {
                device,
                kind: u16::from_le_bytes([event[1], event[2]]),
                code: u16::from_le_bytes([event[3], event[4]]),
                value: i32::from_le_bytes([event[5], event[6], event[7], event[8]]),
            })
        })
        .collect()
}

/// A display-sized BGRA IOSurface: what a server offers, and what IOMobileFramebuffer and Metal
/// take (rows 64-byte aligned).
pub fn bgra_surface(width: u32, height: u32) -> Result<CFRetained<IOSurfaceRef>> {
    const BGRA: i32 = 0x4247_5241; // 'BGRA'
    let bytes_per_row = (width as i64 * 4 + 63) & !63;
    let keys: [&CFString; 5] = unsafe {
        [
            kIOSurfaceWidth,
            kIOSurfaceHeight,
            kIOSurfaceBytesPerElement,
            kIOSurfaceBytesPerRow,
            kIOSurfacePixelFormat,
        ]
    };
    let values = [
        CFNumber::new_i64(width as i64),
        CFNumber::new_i64(height as i64),
        CFNumber::new_i32(4),
        CFNumber::new_i64(bytes_per_row),
        CFNumber::new_i32(BGRA),
    ];
    let values: Vec<&CFNumber> = values.iter().map(|v| &**v).collect();
    let properties = CFDictionary::from_slices(&keys, &values);
    unsafe { IOSurfaceRef::new(properties.as_opaque()) }.context("IOSurfaceCreate failed")
}

/// Where a client finds an anonymous server (same process).
pub struct Endpoint(Object);

/// What the server is told, on an XPC queue.
#[derive(Debug, PartialEq, Eq)]
pub enum ServerEvent {
    /// A client took the surfaces; all of them are the client's until it hands one over.
    Connected,
    /// The client finished drawing into this surface; it is the server's until `release`.
    Frame(usize),
    /// The client went away; the surfaces are the server's again.
    Disconnected,
}

type ServerHandler = dyn Fn(ServerEvent) + Send + Sync;

/// The serving side: tpd, or the test viewer.
pub struct Server {
    listener: Connection,
    peer: Arc<Mutex<Option<Connection>>>,
}

impl Server {
    /// Serves on a launchd Mach service this process's job declares.
    pub fn listen(
        service: &str,
        client_uid: libc::uid_t,
        config: DisplayConfig,
        surfaces: Vec<CFRetained<IOSurfaceRef>>,
        on_event: impl Fn(ServerEvent) + Send + Sync + 'static,
    ) -> Result<Server> {
        Server::start(Connection::listen(service)?, client_uid, config, surfaces, Arc::new(on_event))
    }

    /// Serves on an anonymous listener, for a client in this process.
    pub fn anonymous(
        config: DisplayConfig,
        surfaces: Vec<CFRetained<IOSurfaceRef>>,
        on_event: impl Fn(ServerEvent) + Send + Sync + 'static,
    ) -> Result<(Server, Endpoint)> {
        let listener = Connection::anonymous();
        let endpoint = Endpoint(listener.endpoint());
        let uid = unsafe { libc::geteuid() };
        Ok((Server::start(listener, uid, config, surfaces, Arc::new(on_event))?, endpoint))
    }

    fn start(
        listener: Connection,
        client_uid: libc::uid_t,
        config: DisplayConfig,
        surfaces: Vec<CFRetained<IOSurfaceRef>>,
        on_event: Arc<ServerHandler>,
    ) -> Result<Server> {
        ensure!(surfaces.len() == SURFACES, "{} surfaces, not {SURFACES}", surfaces.len());
        let offer = Arc::new(Offer { config, surfaces });
        let peer: Arc<Mutex<Option<Connection>>> = Arc::default();
        listener.start({
            let peer = peer.clone();
            move |event| {
                let Event::Connection(object) = event else { return };
                let connection = Connection::from_object(object);
                if connection.euid() != client_uid {
                    connection.cancel();
                    return;
                }
                connection.start({
                    let (peer, on_event, offer, this) = (peer.clone(), on_event.clone(), offer.clone(), connection.clone());
                    move |event| serve(&peer, &*on_event, &offer, &this, event)
                });
            }
        });
        Ok(Server { listener, peer })
    }

    /// Hands a surface back to the client: the server no longer shows it.
    pub fn release(&self, surface: usize) {
        let message = Dictionary::new();
        message.set_str(c"kind", c"release").set_i64(c"surface", surface as i64);
        self.send(&message);
    }

    pub fn input(&self, events: &[InputEvent]) {
        let message = Dictionary::new();
        message.set_str(c"kind", c"input").set_data(c"events", &pack(events));
        self.send(&message);
    }

    fn send(&self, message: &Dictionary) {
        if let Some(peer) = &*self.peer.lock().expect("peer lock") {
            peer.send(&message.0);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(peer) = self.peer.lock().expect("peer lock").take() {
            peer.cancel();
        }
        self.listener.cancel();
    }
}

/// What every client is given.
struct Offer {
    config: DisplayConfig,
    surfaces: Vec<CFRetained<IOSurfaceRef>>,
}

// SAFETY: IOSurfaces are thread-safe kernel objects; the offer is never mutated.
unsafe impl Send for Offer {}
unsafe impl Sync for Offer {}

/// One event on a client's connection (the server's XPC queue for that client).
fn serve(peer: &Mutex<Option<Connection>>, on_event: &ServerHandler, offer: &Offer, this: &Connection, event: Event) {
    let current = || peer.lock().expect("peer lock").as_ref().is_some_and(|p| p.same(this));
    match event {
        Event::Message(object) => {
            let message = Dictionary(object);
            match message.str(c"kind").map(|kind| kind.to_bytes()) {
                Some(b"hello") => {
                    let Some(reply) = Dictionary::reply_to(&message.0) else { return };
                    reply
                        .set_i64(c"width", offer.config.width.into())
                        .set_i64(c"height", offer.config.height.into())
                        .set_i64(c"dpi", offer.config.dpi.into())
                        .set_surfaces(c"surfaces", &offer.surfaces);
                    if let Some(previous) = peer.lock().expect("peer lock").replace(this.clone()) {
                        previous.cancel();
                        on_event(ServerEvent::Disconnected);
                    }
                    this.send(&reply.0);
                    on_event(ServerEvent::Connected);
                }
                Some(b"frame") if current() => {
                    let surface = message.i64(c"surface");
                    if (0..SURFACES as i64).contains(&surface) {
                        on_event(ServerEvent::Frame(surface as usize));
                    }
                }
                _ => {}
            }
        }
        Event::Closed => {
            let mut peer = peer.lock().expect("peer lock");
            if peer.as_ref().is_some_and(|p| p.same(this)) {
                *peer = None;
                drop(peer);
                on_event(ServerEvent::Disconnected);
            }
        }
        Event::Connection(_) => {}
    }
}

/// What the server offered: the display and its surfaces, in the client's order.
pub struct Display {
    pub config: DisplayConfig,
    pub surfaces: Vec<CFRetained<IOSurfaceRef>>,
}

/// What a client is told, on its XPC queue.
#[derive(Debug, PartialEq, Eq)]
pub enum ClientEvent {
    /// The server no longer shows this surface: the client may draw into it again.
    Release(usize),
    Input(Vec<InputEvent>),
    /// The server went away or replaced this client.
    Closed,
}

/// The drawing side: tpd-linux.
pub struct Client {
    connection: Connection,
}

impl Client {
    /// Connects to a server's launchd Mach service and takes its surfaces.
    pub fn connect(service: &str, on_event: impl Fn(ClientEvent) + Send + Sync + 'static) -> Result<(Client, Display)> {
        Client::start(Connection::to_service(service)?, on_event)
    }

    /// Connects to an anonymous server in this process.
    pub fn connect_endpoint(
        endpoint: &Endpoint,
        on_event: impl Fn(ClientEvent) + Send + Sync + 'static,
    ) -> Result<(Client, Display)> {
        Client::start(Connection::to_endpoint(&endpoint.0), on_event)
    }

    fn start(connection: Connection, on_event: impl Fn(ClientEvent) + Send + Sync + 'static) -> Result<(Client, Display)> {
        connection.start(move |event| match event {
            Event::Message(object) => {
                let message = Dictionary(object);
                match message.str(c"kind").map(|kind| kind.to_bytes()) {
                    Some(b"release") => {
                        let surface = message.i64(c"surface");
                        if (0..SURFACES as i64).contains(&surface) {
                            on_event(ClientEvent::Release(surface as usize));
                        }
                    }
                    Some(b"input") => {
                        if let Some(Ok(events)) = message.data(c"events").map(unpack) {
                            on_event(ClientEvent::Input(events));
                        }
                    }
                    _ => {}
                }
            }
            Event::Closed => on_event(ClientEvent::Closed),
            Event::Connection(_) => {}
        });
        let hello = Dictionary::new();
        hello.set_str(c"kind", c"hello");
        let reply = Dictionary(connection.request(&hello.0).context("the display server did not answer")?);
        let config = DisplayConfig {
            width: u32::try_from(reply.i64(c"width"))?,
            height: u32::try_from(reply.i64(c"height"))?,
            dpi: u32::try_from(reply.i64(c"dpi"))?,
        };
        let surfaces = reply.surfaces(c"surfaces").context("no surfaces in the display's answer")?;
        ensure!(surfaces.len() == SURFACES, "{} surfaces, not {SURFACES}", surfaces.len());
        for surface in &surfaces {
            ensure!(
                surface.width() == config.width as usize && surface.height() == config.height as usize,
                "a surface of {}x{} for a {}x{} display",
                surface.width(),
                surface.height(),
                config.width,
                config.height
            );
        }
        Ok((Client { connection }, Display { config, surfaces }))
    }

    /// Hands a surface the client finished drawing into to the server.
    pub fn frame(&self, surface: usize) {
        let message = Dictionary::new();
        message.set_str(c"kind", c"frame").set_i64(c"surface", surface as i64);
        self.connection.send(&message.0);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.connection.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const CONFIG: DisplayConfig = DisplayConfig {
        width: 64,
        height: 32,
        dpi: 220,
    };

    fn surfaces() -> Vec<CFRetained<IOSurfaceRef>> {
        (0..SURFACES).map(|_| bgra_surface(CONFIG.width, CONFIG.height).unwrap()).collect()
    }

    fn recv<T>(events: &mpsc::Receiver<T>) -> T {
        events.recv_timeout(Duration::from_secs(5)).expect("an event")
    }

    #[test]
    fn input_round_trips() {
        let events = [
            InputEvent { device: Device::Keyboard, kind: 1, code: 30, value: 1 },
            InputEvent { device: Device::Mouse, kind: 2, code: 0, value: -7 },
            InputEvent { device: Device::Pointer, kind: 3, code: 1, value: 1799 },
        ];
        assert_eq!(unpack(&pack(&events)).unwrap(), events);
        assert!(unpack(&[0; 5]).is_err());
        assert!(unpack(&[9, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn surfaces_frames_releases_and_input_cross() {
        let offered = surfaces();
        let ids: Vec<_> = offered.iter().map(|s| s.id()).collect();
        let (server_tx, server_events) = mpsc::channel();
        // Events after the test ends find the receiver gone; they are not part of the test.
        let (server, endpoint) = Server::anonymous(CONFIG, offered, move |e| drop(server_tx.send(e))).unwrap();
        let (client_tx, client_events) = mpsc::channel();
        let (client, display) = Client::connect_endpoint(&endpoint, move |e| drop(client_tx.send(e))).unwrap();

        assert_eq!(display.config, CONFIG);
        // The same surfaces, not copies.
        assert_eq!(display.surfaces.iter().map(|s| s.id()).collect::<Vec<_>>(), ids);
        assert_eq!(recv(&server_events), ServerEvent::Connected);

        client.frame(2);
        assert_eq!(recv(&server_events), ServerEvent::Frame(2));
        server.release(2);
        assert_eq!(recv(&client_events), ClientEvent::Release(2));

        let keys = [InputEvent { device: Device::Keyboard, kind: 1, code: 30, value: 1 }];
        server.input(&keys);
        assert_eq!(recv(&client_events), ClientEvent::Input(keys.to_vec()));

        drop(client);
        assert_eq!(recv(&server_events), ServerEvent::Disconnected);
    }

    #[test]
    fn a_new_client_replaces_the_old_one() {
        let (server_tx, server_events) = mpsc::channel();
        let (server, endpoint) = Server::anonymous(CONFIG, surfaces(), move |e| drop(server_tx.send(e))).unwrap();
        let (first_tx, first_events) = mpsc::channel();
        let (_first, _) = Client::connect_endpoint(&endpoint, move |e| drop(first_tx.send(e))).unwrap();
        assert_eq!(recv(&server_events), ServerEvent::Connected);

        let (second, _) = Client::connect_endpoint(&endpoint, |_| {}).unwrap();
        assert_eq!(recv(&server_events), ServerEvent::Disconnected);
        assert_eq!(recv(&server_events), ServerEvent::Connected);
        assert_eq!(recv(&first_events), ClientEvent::Closed);

        // Only the current client's frames count.
        second.frame(0);
        assert_eq!(recv(&server_events), ServerEvent::Frame(0));
        drop(server);
    }
}
