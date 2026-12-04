//! tpd-session <user>: one login session, run by tpd (root) for its greetd-compatible login.
//! tpd-session --greeter: the login screen's session (console user = the greeter's account).
//!
//! Lines on stdout / stdin:
//!   → `secret <prompt>` | `visible <prompt>`   PAM prompt; tpd answers `response <text>`
//!   → `info <text>` | `error <text>`            PAM messages, no answer
//!   → `authenticated`                           PAM authentication and account checks passed
//!   ← `env KEY=VALUE` …, then `start`           open the session with this environment
//!   → `started <uid>`                           the session agent runs as the user
//!   ← `spawn <shell command>` …                 run in the session, as the user
//!   ← end of input                              logout: stop the commands, close the session
//!   → `failed <reason>`                         and exit 1
//!
//! The session is the macOS login session loginwindow would create: a new audit session for the
//! user, PAM (`/etc/pam.d/tpd`: pam_opendirectory, pam_launchd → the `user/<uid>` launchd
//! domain), the console user published to configd, and the login keychain unlocked (or created
//! on the first login).

mod agents;
mod console;
mod keychain;
mod pam;

use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

pub fn send(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct Account {
    name: String,
    full_name: String,
    uid: libc::uid_t,
    gid: libc::gid_t,
    home: String,
    shell: String,
}

fn account(name: &str) -> Result<Account> {
    let c_name = CString::new(name)?;
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut result = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwnam_r(
            c_name.as_ptr(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    ensure!(status == 0 && !result.is_null(), "unknown user {name}");
    let text = |ptr: *const libc::c_char| unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    Ok(Account {
        name: text(entry.pw_name),
        full_name: text(entry.pw_gecos),
        uid: entry.pw_uid,
        gid: entry.pw_gid,
        home: text(entry.pw_dir),
        shell: text(entry.pw_shell),
    })
}

#[repr(C)]
struct AuditMask {
    success: u32,
    failure: u32,
}

#[repr(C)]
struct AuditTerminal {
    port: i32,
    kind: u32,
    address: [u32; 4],
}

#[repr(C)]
struct AuditInfo {
    auid: u32,
    mask: AuditMask,
    terminal: AuditTerminal,
    asid: i32,
    flags: u64,
}

unsafe extern "C" {
    fn setaudit_addr(info: *const AuditInfo, length: libc::c_int) -> libc::c_int;
    fn getaudit_addr(info: *mut AuditInfo, length: libc::c_int) -> libc::c_int;
}

/// A fresh audit session for the user, flagged like a console login; returns its id.
fn new_audit_session(uid: libc::uid_t) -> Result<i32> {
    const AU_ASSIGN_ASID: i32 = -1;
    const AU_IPV4: u32 = 4;
    const FLAGS: u64 = 0x0010 /* graphic access */ | 0x2000 /* console access */ | 0x4000 /* authenticated */;
    let info = AuditInfo {
        auid: uid,
        mask: AuditMask { success: 0, failure: 0 },
        terminal: AuditTerminal {
            port: 0,
            kind: AU_IPV4,
            address: [0; 4],
        },
        asid: AU_ASSIGN_ASID,
        flags: FLAGS,
    };
    let size = size_of::<AuditInfo>() as libc::c_int;
    ensure!(
        unsafe { setaudit_addr(&info, size) } == 0,
        "setaudit_addr: {}",
        std::io::Error::last_os_error()
    );
    current_audit_session()
}

fn current_audit_session() -> Result<i32> {
    let mut current: AuditInfo = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { getaudit_addr(&mut current, size_of::<AuditInfo>() as libc::c_int) } == 0,
        "getaudit_addr: {}",
        std::io::Error::last_os_error()
    );
    Ok(current.asid)
}

/// The login screen, as macOS has one: the greeter's account (`nobody`) is the console user and
/// its session has the agents daemons look for, so they idle instead of retrying.
fn greeter() -> Result<()> {
    ensure!(unsafe { libc::geteuid() } == 0, "tpd-session must run as root");
    let account = account("nobody")?;
    console::publish(&console::ConsoleUser {
        name: &account.name,
        full_name: &account.full_name,
        uid: account.uid,
        gid: account.gid,
        audit_session: current_audit_session()?,
    })?;
    agents::load(account.uid)
}

/// One control line from stdin, read a byte at a time: the session agent inherits stdin after
/// `start`, so nothing past the current line may be buffered here.
pub fn read_line() -> Option<String> {
    // SAFETY: fd 0 stays open; ManuallyDrop keeps this File from closing it.
    let mut stdin = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(0) });
    let mut line = Vec::new();
    let mut byte = [0u8];
    loop {
        match stdin.read(&mut byte) {
            Ok(0) => return (!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned()),
            Ok(_) if byte[0] == b'\n' => return Some(String::from_utf8_lossy(&line).into_owned()),
            Ok(_) => line.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

fn run(user: &str) -> Result<()> {
    ensure!(unsafe { libc::geteuid() } == 0, "tpd-session must run as root");
    let account = account(user)?;
    let mut pam = pam::Pam::start(user)?;
    pam.authenticate()?;
    send("authenticated");

    let mut environment = Vec::new();
    loop {
        // No `start`: the greeter gave up; nothing was opened.
        let Some(line) = read_line() else {
            return Ok(());
        };
        if line == "start" {
            break;
        }
        let Some((key, value)) = line.strip_prefix("env ").and_then(|e| e.split_once('=')) else {
            bail!("unexpected {line:?} before start");
        };
        environment.push((key.to_owned(), value.to_owned()));
    }

    let password = pam.take_secret();
    if !std::path::Path::new(&account.home).exists() {
        // First login of an account without a home, as loginwindow handles it.
        let status = Command::new("/usr/sbin/createhomedir")
            .args(["-c", "-u", &account.name])
            .status()?;
        ensure!(status.success(), "createhomedir -u {}: {status}", account.name);
    }
    let audit_session = new_audit_session(account.uid)?;
    pam.setcred(pam::PAM_ESTABLISH_CRED)?;
    pam.open_session()?;
    console::publish(&console::ConsoleUser {
        name: &account.name,
        full_name: &account.full_name,
        uid: account.uid,
        gid: account.gid,
        audit_session,
    })?;
    agents::load(account.uid)?;

    // PAM's modules loaded the Objective-C runtime and started threads, so a forked child must
    // exec before it can use any framework: the agent is this binary again, already the user.
    // It inherits the audit session and the user's launchd bootstrap.
    let groups = group_list(&account)?;
    let (uid, gid) = (account.uid, account.gid);
    let (reader, mut writer) = std::io::pipe()?;
    let reader_fd = reader.as_raw_fd();
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--agent")
        .env_clear()
        .envs(session_environment(&account, environment))
        .current_dir(&account.home);
    // SAFETY: only async-signal-safe system calls between fork and exec.
    unsafe {
        command.pre_exec(move || {
            // The password pipe becomes fd 3 (dup2 clears close-on-exec; fd 3 itself needs fcntl).
            let moved = if reader_fd == 3 {
                libc::fcntl(3, libc::F_SETFD, 0)
            } else {
                libc::dup2(reader_fd, 3)
            };
            if moved == -1
                || libc::setgroups(groups.len() as libc::c_int, groups.as_ptr()) == -1
                || libc::setgid(gid) == -1
                || libc::setuid(uid) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
    };
    let mut agent = command.spawn().context("start the session agent")?;
    drop(reader);
    if let Some(mut password) = password {
        writer.write_all(password.as_bytes())?;
        // SAFETY: zeroes are valid UTF-8.
        unsafe { password.as_bytes_mut().fill(0) };
    }
    drop(writer);

    let status = agent.wait()?;
    // Every step runs even if an earlier one fails; the first error is reported.
    let cleanup = [
        agents::unload(account.uid),
        console::clear(),
        pam.close_session(),
        pam.setcred(pam::PAM_DELETE_CRED),
    ];
    cleanup.into_iter().collect::<Result<Vec<()>>>()?;
    ensure!(status.success(), "session agent: {status}");
    Ok(())
}

/// The user's groups for the kernel credential (macOS keeps at most 16 there; Open Directory
/// resolves further memberships itself).
fn group_list(account: &Account) -> Result<Vec<libc::gid_t>> {
    let name = CString::new(account.name.as_str())?;
    let mut groups = vec![0 as libc::c_int; 64];
    let mut count = groups.len() as libc::c_int;
    let status = unsafe {
        libc::getgrouplist(
            name.as_ptr(),
            account.gid as libc::c_int,
            groups.as_mut_ptr(),
            &mut count,
        )
    };
    ensure!(
        status == 0,
        "getgrouplist {}: more than {} groups",
        account.name,
        groups.len()
    );
    /// NGROUPS_MAX in <sys/syslimits.h>.
    const KERNEL_GROUPS: usize = 16;
    Ok(groups[..(count as usize).min(KERNEL_GROUPS)]
        .iter()
        .map(|&g| g as libc::gid_t)
        .collect())
}

fn session_environment(account: &Account, extra: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut environment = vec![
        ("HOME".to_owned(), account.home.clone()),
        ("USER".to_owned(), account.name.clone()),
        ("LOGNAME".to_owned(), account.name.clone()),
        ("SHELL".to_owned(), account.shell.clone()),
        (
            "PATH".to_owned(),
            "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
        ),
    ];
    environment.extend(extra);
    environment
}

/// The user side of the session (`tpd-session --agent`, started by `run` as the user): unlocks
/// the login keychain with the password on fd 3, then runs tpd's commands until tpd closes stdin.
fn agent() -> Result<()> {
    let uid = unsafe { libc::getuid() };
    ensure!(
        uid != 0 && unsafe { libc::geteuid() } == uid,
        "the agent runs as the user"
    );
    let home = std::env::var("HOME").context("HOME")?;

    // SAFETY: fd 3 is the password pipe `run` set up; nothing else owns it.
    let mut password = String::new();
    unsafe { std::fs::File::from_raw_fd(3) }.read_to_string(&mut password)?;
    if !password.is_empty() {
        match keychain::login(&home, &password) {
            Ok(keychain::Outcome::Unlocked) => eprintln!("tpd-session: login keychain unlocked"),
            Ok(keychain::Outcome::Created) => eprintln!("tpd-session: login keychain created"),
            Err(error) => eprintln!("tpd-session: login keychain stays locked: {error:#}"),
        }
        // SAFETY: zeroes are valid UTF-8.
        unsafe { password.as_bytes_mut().fill(0) };
    }
    send(&format!("started {uid}"));

    // The kernel reaps finished commands; logout signals whatever is left of their groups.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    let mut groups: Vec<libc::pid_t> = Vec::new();
    while let Some(line) = read_line() {
        groups.retain(|&group| alive(group));
        let Some(command) = line.strip_prefix("spawn ") else {
            eprintln!("tpd-session: unexpected {line:?}");
            continue;
        };
        // stdout is tpd's protocol channel: commands write their output to stderr (tpd's log).
        let output = std::io::stderr().as_fd().try_clone_to_owned()?;
        match Command::new("/bin/sh")
            .args(["-c", command])
            .stdin(Stdio::null())
            .stdout(Stdio::from(output))
            .process_group(0)
            .spawn()
        {
            Ok(child) => groups.push(child.id() as libc::pid_t),
            Err(error) => eprintln!("tpd-session: spawn {command:?}: {error}"),
        }
    }
    stop(groups);
    Ok(())
}

/// Whether any process of the command's process group is still running.
fn alive(group: libc::pid_t) -> bool {
    (unsafe { libc::killpg(group, 0) }) == 0
}

/// Logout: SIGTERM to every command's process group, SIGKILL to those left after two seconds.
fn stop(mut groups: Vec<libc::pid_t>) {
    for &group in &groups {
        unsafe { libc::killpg(group, libc::SIGTERM) };
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        groups.retain(|&group| alive(group));
        if groups.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for &group in &groups {
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
}

fn main() -> ExitCode {
    // tpd ignores SIGCHLD and the disposition survives exec; the root side waits for the agent.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [flag] if flag == "--agent" => agent(),
        [flag] if flag == "--greeter" => greeter(),
        [user] => run(user),
        _ => {
            eprintln!("usage: tpd-session <user>");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            send(&format!("failed {error:#}"));
            ExitCode::FAILURE
        }
    }
}
