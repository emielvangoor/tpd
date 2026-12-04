//! Apple LaunchAgents that system daemons reach into the console user's session for. They are
//! declared for Aqua (WindowServer) sessions only, so a tpd session would lack them and the
//! daemons retry forever: without audioaccessoryd, audiomxd, launchd and configd together burn
//! ~110% CPU. Each one is loaded from a copy of Apple's plist with the session type changed to
//! Background, the type pam_launchd gives the session. This holds for the login screen too, whose
//! console user is the greeter's account. Only agents that work without WindowServer belong here.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, ensure};

const AGENTS: [&str; 1] = [
    // audioaccessoryd: com.apple.BluetoothServices / AccessoryServices for audiomxd.
    "com.apple.cloudpaird",
];

fn run(command: &mut Command) -> Result<()> {
    let output = command.output().with_context(|| format!("{command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn loaded(uid: libc::uid_t, label: &str) -> Result<bool> {
    let status = Command::new("/bin/launchctl")
        .arg("print")
        .arg(format!("user/{uid}/{label}"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    Ok(status.success())
}

/// Loads the agents into `user/<uid>`; those already there stay.
pub fn load(uid: libc::uid_t) -> Result<()> {
    let directory = PathBuf::from(format!("/var/run/tpd/agents/{uid}"));
    std::fs::create_dir_all(&directory)?;
    for label in AGENTS {
        if loaded(uid, label)? {
            continue;
        }
        let plist = directory.join(format!("{label}.plist"));
        std::fs::copy(format!("/System/Library/LaunchAgents/{label}.plist"), &plist)?;
        run(Command::new("/usr/bin/plutil")
            .args(["-replace", "LimitLoadToSessionType", "-string", "Background"])
            .arg(&plist))?;
        run(Command::new("/bin/launchctl")
            .arg("bootstrap")
            .arg(format!("user/{uid}"))
            .arg(&plist))?;
    }
    Ok(())
}

/// Logout: removes them again. launchd may have dropped them already with the session's last
/// process (`bootout` then exits with ESRCH, 3), which is the state logout wants.
pub fn unload(uid: libc::uid_t) -> Result<()> {
    for label in AGENTS {
        let status = Command::new("/bin/launchctl")
            .arg("bootout")
            .arg(format!("user/{uid}/{label}"))
            .status()?;
        ensure!(
            status.success() || status.code() == Some(libc::ESRCH),
            "launchctl bootout user/{uid}/{label}: {status}"
        );
    }
    Ok(())
}
