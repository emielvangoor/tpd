//! A stand-in for the Linux VM, to test tpd's display and input paths where no VM can run (the
//! macOS development guest): it connects to tpd's display service, draws a moving pattern into
//! the surfaces it owns at about 30 frames per second, hands each over with `frame`, and prints
//! every input batch the server sends.
//!
//! The service only admits the user named in tpd's `[linux]` config, so run it as that user:
//!
//!   fake-vm dev.tpd.display
//!
//! Installed as /usr/local/bin/tpd-linux, tpd starts it as it starts the real runner (`run
//! --display <service>`) and ends sessions with `exec <command>`, which does nothing here.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef};
use tpd_display::{Client, ClientEvent, SURFACES};

const FRAME: Duration = Duration::from_millis(33);
/// Width in pixels of the white bar that sweeps across the pattern.
const BAR: usize = 64;

/// Hue in degrees at full saturation and value, as BGRA (alpha opaque).
fn hue_bgra(hue: f32) -> [u8; 4] {
    let sector = (hue / 60.0) % 6.0;
    let ramp = 1.0 - (sector % 2.0 - 1.0).abs();
    let (r, g, b) = match sector as u32 {
        0 => (1.0, ramp, 0.0),
        1 => (ramp, 1.0, 0.0),
        2 => (0.0, 1.0, ramp),
        3 => (0.0, ramp, 1.0),
        4 => (ramp, 0.0, 1.0),
        _ => (1.0, 0.0, ramp),
    };
    [(b * 255.0) as u8, (g * 255.0) as u8, (r * 255.0) as u8, 255]
}

/// Fills `surface` for frame number `frame`: a solid color that cycles through the hues, with a
/// white bar moving across it. Every row is the same, so one row is built and copied.
fn draw(surface: &IOSurfaceRef, frame: u64) -> Result<()> {
    let (width, height, stride) = (surface.width(), surface.height(), surface.bytes_per_row());
    let color = hue_bgra((frame * 2 % 360) as f32);
    let mut row: Vec<u8> = color.repeat(width);
    let start = (frame as usize * 16) % width;
    for x in start..(start + BAR).min(width) {
        row[x * 4..x * 4 + 4].copy_from_slice(&[255; 4]);
    }

    let options = IOSurfaceLockOptions(0);
    let locked = unsafe { surface.lock(options, std::ptr::null_mut()) };
    ensure!(locked == 0, "IOSurfaceLock: {locked:#x}");
    let base = surface.base_address().as_ptr().cast::<u8>();
    for y in 0..height {
        // SAFETY: the surface is locked, and row `y` of `height` rows of `stride` bytes lies
        // inside it, with `width * 4 <= stride`.
        unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), base.add(y * stride), row.len()) };
    }
    let unlocked = unsafe { surface.unlock(options, std::ptr::null_mut()) };
    ensure!(unlocked == 0, "IOSurfaceUnlock: {unlocked:#x}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let service = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [service] | ["run", "--display", service] => service.to_string(),
        ["exec", command @ ..] => {
            println!("fake-vm: not running {:?}", command.join(" "));
            return Ok(());
        }
        _ => bail!("usage: fake-vm <service> | fake-vm run --display <service> | fake-vm exec <command…>"),
    };

    let (events, incoming) = mpsc::channel();
    let (client, display) =
        Client::connect(&service, move |event| drop(events.send(event))).with_context(|| format!("connect to {service}"))?;
    println!(
        "fake-vm: {} display {}x{} at {} dpi",
        service, display.config.width, display.config.height, display.config.dpi
    );

    // After connecting every surface is ours; a frame given away comes back with `Release`.
    let mut owned: VecDeque<usize> = (0..SURFACES).collect();
    let (mut frame, mut next) = (0u64, Instant::now());
    loop {
        match incoming.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(ClientEvent::Release(surface)) => owned.push_back(surface),
            Ok(ClientEvent::Input(batch)) => println!("input: {batch:?}"),
            Ok(ClientEvent::Closed) => bail!("the display server went away"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                next += FRAME;
                // Every surface is with the server: skip this frame rather than draw into one it shows.
                let Some(surface) = owned.pop_front() else { continue };
                draw(&display.surfaces[surface], frame)?;
                frame += 1;
                client.frame(surface);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the display client stopped"),
        }
    }
}
