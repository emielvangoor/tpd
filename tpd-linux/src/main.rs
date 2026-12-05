//! tpd-linux: the headless Linux VM that runs the desktop for tpd (libkrun, Alpine Linux + Nix).
//!
//! The session's desktop, Hyprland, runs in the VM; Linux apps run inside Hyprland. It reaches tpd
//! either through a display (`run --display`: the VM's virtio-gpu scanouts are drawn into tpd's
//! surfaces, input comes back as virtio-input) or, in development, a `waypipe server` in the VM
//! and a `waypipe client` next to tpd.
//!
//!   tpd-linux create              build ~/.tpd/linux/root.img (Alpine, Nix, GPU drivers, Hyprland)
//!   tpd-linux run                 boot it; vsock 6000 → $DIR/waypipe.sock, $DIR/agent.sock → 6001,
//!                                 6002 → $DIR/stats.sock (the Mac's figures for `tpd-stats`)
//!   tpd-linux run --display <service>
//!                                 also give the VM the display of the server on the launchd Mach
//!                                 service <service> (tpd, or `view`) and its input devices
//!   tpd-linux update              upgrade the image's GPU drivers and Hyprland in place
//!   tpd-linux view --service <name>
//!                                 the test viewer: serves this Mac's fullscreen area at native
//!                                 pixels (1:1 in fullscreen) in a window; run it as a launchd job
//!                                 whose MachServices has <name>
//!   tpd-linux exec <command…>     run a command in the VM's session (through the agent)
//!   tpd-linux relay <from> <to>   forward connections: unix:PATH or tcp:HOST:PORT on either side
//!
//! Every boot attaches $DIR/home.img (made on first use) for /home/tpd, which `create` never
//! touches, and shares tpd-linux/guest from this checkout at /tpd: init.sh and the session's
//! scripts are the repo's, without a new image.
//!
//! The VM's waypipe connections need `waypipe --compress none -s $DIR/waypipe.sock client` running
//! where tpd's WAYLAND_DISPLAY is. `TPD_LINUX_DIR` overrides ~/.tpd/linux; `TPD_LINUX_AGENT`
//! (unix:PATH or tcp:HOST:PORT) overrides the agent address for `exec`.

mod display;
mod input;
mod keymap;
mod krun;
mod link;
mod mac_input;
mod relay;
mod stats;
mod viewer;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

const ALPINE_VERSION: &str = "3.25.0";
const ALPINE_SHA256: &str = "d5b86450b26f7c28fd3a9384615e5b7054d1fb16addcabd8444478598dfb7672";
/// Sparse: only written blocks take space on the Mac (the Nix store grows with apps).
const DISK_SIZE: &str = "64G";
const CPUS: u8 = 4;
const RAM_MIB: u32 = 4096;
/// Guest → host: each app's waypipe server.
const WAYPIPE_PORT: u32 = 6000;
/// Host → guest: the launch agent.
const AGENT_PORT: u32 = 6001;
/// Guest → host: `tpd-stats`, the Mac's figures (stats.rs).
const STATS_PORT: u32 = 6002;
/// What `run` shares with the guest at /tpd: init.sh and everything it uses, read at every boot.
const GUEST_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/guest");

/// Files `create` copies into the bootstrap root; bootstrap.sh installs them into the image.
const GUEST_FILES: [(&str, &str); 9] = [
    ("bootstrap.sh", include_str!("../guest/bootstrap.sh")),
    ("provision.sh", include_str!("../guest/provision.sh")),
    ("hyprland.lua", include_str!("../guest/hyprland.lua")),
    ("gpu-flake.nix", include_str!("../guest/gpu/flake.nix")),
    (
        "mesa-venus-blob-alignment.patch",
        include_str!("../guest/gpu/mesa-venus-blob-alignment.patch"),
    ),
    (
        "mesa-wsi-wayland-native-usage.patch",
        include_str!("../guest/gpu/mesa-wsi-wayland-native-usage.patch"),
    ),
    (
        "mesa-zink-linear-modifier-usage.patch",
        include_str!("../guest/gpu/mesa-zink-linear-modifier-usage.patch"),
    ),
    (
        "mesa-zink-kopper-window-destroyed.patch",
        include_str!("../guest/gpu/mesa-zink-kopper-window-destroyed.patch"),
    ),
    (
        "aquamarine-wayland-buffer-scale.patch",
        include_str!("../guest/gpu/aquamarine-wayland-buffer-scale.patch"),
    ),
];

fn dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("TPD_LINUX_DIR") {
        return Ok(dir.into());
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(Path::new(&home).join(".tpd/linux"))
}

fn path_str(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("non-UTF-8 path {}", path.display()))
}

fn run_checked(command: &mut Command) -> Result<()> {
    let status = command.status().with_context(|| format!("run {command:?}"))?;
    ensure!(status.success(), "{command:?} failed: {status}");
    Ok(())
}

/// Downloads the pinned Alpine minirootfs, then builds the root disk from inside a bootstrap VM
/// so that Linux ownership and modes are set by Linux.
fn create() -> Result<()> {
    let dir = dir()?;
    std::fs::create_dir_all(&dir)?;
    let image = dir.join("root.img");
    ensure!(!image.exists(), "{} exists; delete it to recreate", image.display());

    let tarball = dir.join(format!("alpine-minirootfs-{ALPINE_VERSION}-aarch64.tar.gz"));
    if !tarball.exists() {
        let url = format!(
            "https://dl-cdn.alpinelinux.org/alpine/v{}/releases/aarch64/alpine-minirootfs-{ALPINE_VERSION}-aarch64.tar.gz",
            &ALPINE_VERSION[..ALPINE_VERSION.rfind('.').expect("x.y.z")]
        );
        run_checked(Command::new("curl").args(["-fsSL", "-o"]).arg(&tarball).arg(&url))?;
    }
    let sum = Command::new("shasum").args(["-a", "256"]).arg(&tarball).output()?;
    ensure!(
        String::from_utf8_lossy(&sum.stdout).starts_with(ALPINE_SHA256),
        "{} does not match the pinned SHA-256",
        tarball.display()
    );

    // The bootstrap root: Alpine unpacked on the host, plus the tarball and scripts under /tpd.
    let bootstrap = dir.join("bootstrap");
    if bootstrap.exists() {
        std::fs::remove_dir_all(&bootstrap)?;
    }
    std::fs::create_dir_all(bootstrap.join("tpd/guest"))?;
    run_checked(Command::new("tar").arg("xzf").arg(&tarball).arg("-C").arg(&bootstrap))?;
    std::fs::copy(&tarball, bootstrap.join("tpd/alpine-minirootfs.tar.gz"))?;
    for (name, text) in GUEST_FILES {
        let path = bootstrap.join("tpd/guest").join(name);
        std::fs::write(&path, text)?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    }

    ext4_image(&image, "tpd-linux")?;

    // krun_start_enter takes over the process: the bootstrap VM runs as a child.
    let status = Command::new(std::env::current_exe()?)
        .args(["vm-bootstrap", path_str(&bootstrap)?, path_str(&image)?])
        .status()?;
    std::fs::remove_dir_all(&bootstrap)?;
    if !status.success() {
        std::fs::remove_file(&image)?;
        bail!("bootstrap VM failed: {status}");
    }
    println!("created {}", image.display());
    Ok(())
}

/// A new sparse ext4 disk image of DISK_SIZE.
fn ext4_image(path: &Path, label: &str) -> Result<()> {
    let mke2fs = std::env::var("MKE2FS").unwrap_or_else(|_| "/opt/homebrew/opt/e2fsprogs/sbin/mke2fs".into());
    run_checked(Command::new("truncate").args(["-s", DISK_SIZE]).arg(path))?;
    run_checked(Command::new(&mke2fs).args(["-q", "-t", "ext4", "-L", label]).arg(path))
}

fn vm_bootstrap(root: &str, image: &str) -> Result<()> {
    let vm = krun::Vm::new(CPUS, RAM_MIB)?;
    vm.root_dir(root)?;
    vm.disk("root", image)?;
    vm.exec("/tpd/guest/bootstrap.sh", &[], &["PATH=/usr/sbin:/usr/bin:/sbin:/bin"])?;
    match vm.start()? {}
}

/// The Mac's time zone ("Europe/Amsterdam"), for the VM's clock: /etc/localtime links into zoneinfo.
fn host_time_zone() -> Result<String> {
    let target = std::fs::read_link("/etc/localtime").context("read /etc/localtime")?;
    let target = target.to_string_lossy();
    let (_, zone) = target
        .split_once("zoneinfo/")
        .with_context(|| format!("unexpected /etc/localtime → {target}"))?;
    Ok(zone.to_owned())
}

/// The Mac's physical memory in bytes (hw.memsize).
fn host_memory() -> Result<u64> {
    let mut bytes = 0u64;
    let mut size = size_of::<u64>();
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut bytes).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    ensure!(status == 0, "sysctl hw.memsize: {}", std::io::Error::last_os_error());
    Ok(bytes)
}

/// The GPU's host-visible window, as krunkit sizes it: RAM plus window must stay below the 36-bit
/// (64 GiB) guest address limit, less 2 GiB for the start address and rounding.
fn gpu_window() -> Result<u64> {
    let ram_rounded_mib = (RAM_MIB as u64 / 1024 + 1) * 1024;
    Ok(((63_488 - ram_rounded_mib) << 20).min(host_memory()?))
}

/// The VM every boot of the image shares: root.img (/dev/vda) as root, home.img (/dev/vdb, made
/// on first use) for /home/tpd, GUEST_DIR at /tpd, the GPU, and init.sh started from the share,
/// with `env` for it.
fn boot(dir: &Path, env: &[&str]) -> Result<krun::Vm> {
    let image = dir.join("root.img");
    ensure!(image.exists(), "no {}: run `tpd-linux create` first", image.display());
    let home = dir.join("home.img");
    if !home.exists() {
        ext4_image(&home, "tpd-home")?;
    }
    let vm = krun::Vm::new(CPUS, RAM_MIB)?;
    vm.disk("root", path_str(&image)?)?;
    vm.disk("home", path_str(&home)?)?;
    vm.root_disk_remount("/dev/vda", "ext4")?;
    vm.share("tpd", GUEST_DIR)?;
    vm.console_output(path_str(&dir.join("console.log"))?)?;
    vm.gpu_venus(gpu_window()?)?;
    let tz = format!("TZ={}", host_time_zone()?);
    let mut env = env.to_vec();
    env.extend(["PATH=/usr/sbin:/usr/bin:/sbin:/bin", "LANG=C.UTF-8", &tz]);
    vm.exec(
        "/bin/sh",
        &["-c", "mkdir -p /tpd && mount -t virtiofs tpd /tpd && exec /bin/sh /tpd/init.sh"],
        &env,
    )?;
    Ok(vm)
}

/// Boots the image and runs the launch agent until the VM is shut down; with a display
/// `service`, the VM's display and input are that server's, else its desktop reaches tpd through
/// waypipe. The guest learns which from TPD_LINUX_DISPLAY (init.sh).
fn run(display: Option<&str>) -> Result<()> {
    // Before the VM is configured: it takes its display's size from the server.
    let link = display.map(link::Link::connect).transpose()?;
    let dir = dir()?;
    let agent = dir.join("agent.sock");
    let _ = std::fs::remove_file(&agent);
    let display_env = if link.is_some() {
        "TPD_LINUX_DISPLAY=virtio-gpu"
    } else {
        "TPD_LINUX_DISPLAY=waypipe"
    };
    let vm = boot(&dir, &[display_env])?;
    if link.is_none() {
        vm.vsock_port(WAYPIPE_PORT, path_str(&dir.join("waypipe.sock"))?, false)?;
    }
    vm.vsock_port(AGENT_PORT, path_str(&agent)?, true)?;
    let stats = dir.join("stats.sock");
    stats::serve(&stats)?;
    vm.vsock_port(STATS_PORT, path_str(&stats)?, false)?;
    if let Some(link) = link {
        link.attach(&vm)?;
    }
    eprintln!("tpd-linux: booting (console: {})", dir.join("console.log").display());
    match vm.start()? {}
}

/// Upgrades the image's GPU drivers and desktop from GUEST_DIR's flake in place (init.sh,
/// TPD_LINUX_TASK=update); the VM powers off when done. No display, no agent: nothing else runs.
fn update() -> Result<()> {
    let dir = dir()?;
    let vm = boot(&dir, &["TPD_LINUX_DISPLAY=none", "TPD_LINUX_TASK=update"])?;
    eprintln!("tpd-linux: updating (console: {})", dir.join("console.log").display());
    match vm.start()? {}
}

/// Asks the agent to start `command` (one shell command line) in the VM.
fn exec(command: &[String]) -> Result<()> {
    ensure!(!command.is_empty(), "usage: tpd-linux exec <command…>");
    let address = match std::env::var("TPD_LINUX_AGENT") {
        Ok(address) => address,
        Err(_) => format!("unix:{}", path_str(&dir()?.join("agent.sock"))?),
    };
    let line = command.join(" ");
    ensure!(!line.contains('\n'), "the command must be one line");
    let reply = relay::request(&address, &format!("{line}\n"))?;
    ensure!(reply.starts_with("ok"), "agent: {reply}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("create") => create(),
        Some("run") if args.len() == 1 => krun::ensure_kernel_on_path().and_then(|()| run(None)),
        Some("update") if args.len() == 1 => krun::ensure_kernel_on_path().and_then(|()| update()),
        Some("run") if args.len() == 3 && args[1] == "--display" => {
            krun::ensure_kernel_on_path().and_then(|()| run(Some(&args[2])))
        }
        Some("view") if args.len() == 3 && args[1] == "--service" => viewer::run(&args[2]),
        Some("exec") => exec(&args[1..]),
        Some("relay") if args.len() == 3 => relay::serve(&args[1], &args[2]),
        Some("vm-bootstrap") if args.len() == 3 => {
            krun::ensure_kernel_on_path().and_then(|()| vm_bootstrap(&args[1], &args[2]))
        }
        _ => {
            eprintln!(
                "usage: tpd-linux create | run [--display <service>] | update | view --service <name> | exec <command…> | relay <from> <to>"
            );
            std::process::exit(2);
        }
    }
}
