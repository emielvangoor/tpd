//! tpd: a Wayland compositor that owns the macOS display through IOMobileFramebuffer, renders with
//! Metal and reads keyboards and pointers through IOHIDManager.

mod config;
mod handlers;
mod input;
mod iomfb;
mod layout;
mod renderer;
mod state;
mod workspace_protocol;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use smithay::reexports::calloop::channel::Event;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{info, warn};

use crate::config::Config;
use crate::handlers::ClientState;
use crate::iomfb::Framebuffer;
use crate::renderer::Renderer;
use crate::state::Tpd;

/// Where tpd's installer puts the bundled xkeyboard-config database.
const XKB_ROOT: &str = "/usr/local/share/tpd/xkb";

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

/// macOS has no XKB data; tpd ships xkeyboard-config and points libxkbcommon at it.
fn ensure_xkb_root() -> Result<()> {
    if std::env::var_os("XKB_CONFIG_ROOT").is_some() {
        return Ok(());
    }
    anyhow::ensure!(
        Path::new(XKB_ROOT).join("rules/evdev").exists(),
        "no XKB data in {XKB_ROOT} (install it or set XKB_CONFIG_ROOT)"
    );
    unsafe { std::env::set_var("XKB_CONFIG_ROOT", XKB_ROOT) };
    Ok(())
}

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).init();
    ensure_runtime_dir()?;
    ensure_xkb_root()?;
    // Spawned programs are never waited for; let the kernel reap them.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    let (config, config_path) = Config::load()?;
    info!(
        "config: {}",
        config_path.map_or("defaults".into(), |path| path.display().to_string())
    );

    let framebuffer = Framebuffer::open()?;
    info!(
        "display: {} {}x{}",
        framebuffer.service_class, framebuffer.width, framebuffer.height
    );
    let renderer = Renderer::new(&framebuffer)?;

    let mut event_loop: EventLoop<Tpd> = EventLoop::try_new()?;
    let display: Display<Tpd> = Display::new()?;
    let socket = ListeningSocketSource::new_auto()?;
    let socket_name = socket.socket_name().to_string_lossy().into_owned();
    info!(
        "WAYLAND_DISPLAY={socket_name} XDG_RUNTIME_DIR={}",
        std::env::var("XDG_RUNTIME_DIR")?
    );
    let mut tpd = Tpd::new(
        display.handle(),
        event_loop.get_signal(),
        socket_name,
        config,
        framebuffer,
        renderer,
    )?;

    let handle = event_loop.handle();
    handle
        .insert_source(socket, |stream, _, tpd| {
            if let Err(error) = tpd.display.insert_client(stream, Arc::new(ClientState::default())) {
                warn!("rejected client: {error}");
            }
        })
        .map_err(|e| e.error)?;
    handle
        .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, tpd| {
            // Safety: the display is not dropped while the event loop runs.
            unsafe { display.get_mut().dispatch_clients(tpd)? };
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.error)?;
    handle
        .insert_source(input::start()?, |event, _, tpd| {
            if let Event::Msg(event) = event {
                tpd.handle_input(event);
            }
        })
        .map_err(|e| e.error)?;
    // Frame clock: the output's refresh period. IOMFB vsync notifications are enabled without
    // error on the paravirtual display but never delivered there (docs/milestones/m3.md).
    let refresh_mhz = tpd
        .output
        .current_mode()
        .expect("output mode is set at startup")
        .refresh;
    let frame = Duration::from_micros(1_000_000_000 / refresh_mhz as u64);
    handle
        .insert_source(Timer::immediate(), move |_, _, tpd| {
            if let Err(error) = tpd.tick() {
                warn!("frame failed: {error:#}");
            }
            TimeoutAction::ToDuration(frame)
        })
        .map_err(|e| e.error)?;

    for command in tpd.config.autostart.clone() {
        tpd.spawn(&command);
    }
    event_loop.run(None, &mut tpd, |tpd| {
        if let Err(error) = tpd.display.flush_clients() {
            warn!("flush_clients: {error}");
        }
    })?;
    info!("tpd exiting");
    Ok(())
}
