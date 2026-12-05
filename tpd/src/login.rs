//! Console login, in the role greetd plays on Linux: tpd serves greetd's IPC protocol on
//! GREETD_SOCKET to a greeter (tpd-greeter, or any greetd greeter) and runs the login through
//! `tpd-session` (PAM, the user's launchd domain, keychain). After login every
//! program tpd starts runs in that session as the user; logout ends it and the greeter returns.

use std::collections::VecDeque;
use std::io::{PipeReader, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use greetd_ipc::codec::SyncCodec;
use greetd_ipc::{AuthMessageType, ErrorType, Request, Response};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use tracing::{info, warn};

use crate::handlers::ClientState;
use crate::state::Tpd;

pub const GREETD_SOCKET: &str = "/var/run/tpd/greetd.sock";
const SESSION_HELPER: &str = "/usr/local/bin/tpd-session";
/// The greeter runs as `nobody` (uid and gid -2).
const GREETER_ID: u32 = u32::MAX - 1;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Authenticating,
    Authenticated,
    Starting,
    Running { uid: u32 },
}

/// The connected greeter's greetd connection.
struct Greeter {
    stream: UnixStream,
    token: RegistrationToken,
    buffer: Vec<u8>,
    /// A request waits for the session helper's next line.
    waiting: bool,
}

pub struct Login {
    handle: LoopHandle<'static, Tpd>,
    phase: Phase,
    greeter: Option<Greeter>,
    helper: Option<ChildStdin>,
    helper_pid: Option<u32>,
    /// Helper lines not yet passed to the greeter.
    queued: VecDeque<Response>,
    /// The last auth message was a question: the greeter's answer goes to PAM.
    question: bool,
    /// The greeter's `start_session` command, run once the session is up.
    command: Vec<String>,
}

/// One greetd frame: a native-endian u32 length, then JSON.
fn take_frame(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let length = u32::from_ne_bytes(buffer.get(..4)?.try_into().expect("4 bytes")) as usize;
    if buffer.len() < 4 + length {
        return None;
    }
    let frame = buffer[4..4 + length].to_vec();
    buffer.drain(..4 + length);
    Some(frame)
}

/// The response a `tpd-session` line stands for (see tpd-session's protocol).
fn helper_response(line: &str, phase: Phase) -> Option<Response> {
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    let message = |kind| Response::AuthMessage {
        auth_message_type: kind,
        auth_message: rest.to_owned(),
    };
    Some(match word {
        "secret" => message(AuthMessageType::Secret),
        "visible" => message(AuthMessageType::Visible),
        "info" => message(AuthMessageType::Info),
        "error" => message(AuthMessageType::Error),
        "authenticated" | "started" => Response::Success,
        "failed" => Response::Error {
            error_type: if phase == Phase::Authenticating {
                ErrorType::AuthError
            } else {
                ErrorType::Error
            },
            description: rest.to_owned(),
        },
        _ => return None,
    })
}

fn error(description: &str) -> Response {
    Response::Error {
        error_type: ErrorType::Error,
        description: description.to_owned(),
    }
}

/// Logs each line a child writes to `output` as `name: line`; when the child closes it (it
/// exited), runs `on_exit`.
pub fn log_output(
    handle: &LoopHandle<'static, Tpd>,
    name: &'static str,
    output: PipeReader,
    on_exit: impl FnOnce(&mut Tpd) + 'static,
) -> Result<()> {
    let mut pending = Vec::new();
    let mut on_exit = Some(on_exit);
    handle
        .insert_source(Generic::new(output, Interest::READ, Mode::Level), move |_, output, tpd| {
            let mut chunk = [0u8; 1024];
            // SAFETY: the pipe is not replaced while registered.
            let read = unsafe { output.get_mut() }.read(&mut chunk)?;
            pending.extend_from_slice(&chunk[..read]);
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                info!("{name}: {}", String::from_utf8_lossy(&pending[..end]));
                pending.drain(..=end);
            }
            if read > 0 {
                return Ok(PostAction::Continue);
            }
            if let Some(on_exit) = on_exit.take() {
                on_exit(tpd);
            }
            Ok(PostAction::Remove)
        })
        .map_err(|e| e.error)?;
    Ok(())
}

/// Single-quotes `argument` for /bin/sh.
fn quote(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}

impl Login {
    /// Listens on GREETD_SOCKET, reachable by the greeter's user only.
    pub fn new(handle: LoopHandle<'static, Tpd>) -> Result<Self> {
        let directory = std::path::Path::new(GREETD_SOCKET)
            .parent()
            .expect("socket has a directory");
        std::fs::create_dir_all(directory)?;
        let _ = std::fs::remove_file(GREETD_SOCKET);
        let listener = UnixListener::bind(GREETD_SOCKET).with_context(|| format!("listen {GREETD_SOCKET}"))?;
        std::os::unix::fs::chown(GREETD_SOCKET, Some(GREETER_ID), Some(GREETER_ID))?;
        std::fs::set_permissions(GREETD_SOCKET, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                |_, listener, tpd| {
                    let (stream, _) = listener.accept()?;
                    tpd.greeter_connected(stream);
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| e.error)?;
        Ok(Self {
            handle,
            phase: Phase::Idle,
            greeter: None,
            helper: None,
            helper_pid: None,
            queued: VecDeque::new(),
            question: false,
            command: Vec::new(),
        })
    }

    pub fn session_running(&self) -> bool {
        matches!(self.phase, Phase::Running { .. })
    }

    fn reply(&mut self, response: Response) {
        let Some(greeter) = self.greeter.as_mut() else {
            return;
        };
        greeter.waiting = false;
        if let Err(error) = response.write_to(&mut greeter.stream) {
            warn!("greeter: {error}");
        }
    }

    /// Passes the next helper response to a waiting greeter.
    fn flush(&mut self) {
        if self.greeter.as_ref().is_some_and(|g| g.waiting)
            && let Some(response) = self.queued.pop_front()
        {
            self.reply(response);
        }
    }

    fn send(&mut self, line: &str) {
        if let Some(helper) = self.helper.as_mut()
            && let Err(error) = writeln!(helper, "{line}")
        {
            warn!("tpd-session: {error}");
        }
    }
}

impl Tpd {
    fn greeter_connected(&mut self, stream: UnixStream) {
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        let token =
            self.login
                .handle
                .insert_source(Generic::new(reader, Interest::READ, Mode::Level), |_, stream, tpd| {
                    let mut chunk = [0u8; 4096];
                    // SAFETY: the stream is not replaced while registered.
                    let read = unsafe { stream.get_mut() }.read(&mut chunk)?;
                    Ok(tpd.greeter_data(&chunk[..read]))
                });
        let Ok(token) = token else {
            return;
        };
        if let Some(previous) = self.login.greeter.replace(Greeter {
            stream,
            token,
            buffer: Vec::new(),
            waiting: false,
        }) {
            self.login.handle.remove(previous.token);
        }
    }

    fn greeter_data(&mut self, data: &[u8]) -> PostAction {
        let Some(greeter) = self.login.greeter.as_mut() else {
            return PostAction::Remove;
        };
        if data.is_empty() {
            self.login.greeter = None;
            // A greeter that leaves mid-login cancels it.
            if matches!(self.login.phase, Phase::Authenticating | Phase::Authenticated) {
                self.cancel_login();
            }
            return PostAction::Remove;
        }
        greeter.buffer.extend_from_slice(data);
        while let Some(frame) = self.login.greeter.as_mut().and_then(|g| take_frame(&mut g.buffer)) {
            match serde_json::from_slice::<Request>(&frame) {
                Ok(request) => self.greeter_request(request),
                Err(problem) => self.login.reply(error(&format!("bad request: {problem}"))),
            }
        }
        PostAction::Continue
    }

    fn greeter_request(&mut self, request: Request) {
        let login = &mut self.login;
        match request {
            Request::CreateSession { username } => {
                if login.phase != Phase::Idle || login.helper.is_some() {
                    return login.reply(error("a session is already in progress"));
                }
                if username.is_empty() || username.contains(char::is_whitespace) {
                    return login.reply(error("invalid user name"));
                }
                if let Err(problem) = self.start_helper(&username) {
                    return self.login.reply(error(&format!("{problem:#}")));
                }
                self.login.phase = Phase::Authenticating;
                self.wait_for_helper();
            }
            Request::PostAuthMessageResponse { response } => {
                if login.phase != Phase::Authenticating {
                    return login.reply(error("no authentication in progress"));
                }
                if login.question {
                    login.question = false;
                    let answer = response.unwrap_or_default();
                    if answer.contains('\n') {
                        return login.reply(error("answers are one line"));
                    }
                    login.send(&format!("response {answer}"));
                }
                self.wait_for_helper();
            }
            Request::StartSession { cmd, env } => {
                if login.phase != Phase::Authenticated {
                    return login.reply(error("not authenticated"));
                }
                if env.iter().any(|e| !e.contains('=') || e.contains('\n')) {
                    return login.reply(error("environment entries are KEY=VALUE"));
                }
                let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
                let socket = self.socket_name.clone();
                login.send(&format!("env WAYLAND_DISPLAY={socket}"));
                login.send(&format!("env XDG_RUNTIME_DIR={runtime}"));
                login.send("env XDG_SESSION_TYPE=wayland");
                // The session's `tpd-linux exec` finds the VM's agent socket.
                if let Some(linux) = &self.config.linux {
                    login.send(&format!("env TPD_LINUX_DIR={}", linux.dir.display()));
                }
                for entry in &env {
                    login.send(&format!("env {entry}"));
                }
                login.send("start");
                login.command = cmd;
                login.phase = Phase::Starting;
                self.wait_for_helper();
            }
            Request::CancelSession => {
                if matches!(login.phase, Phase::Authenticating | Phase::Authenticated) {
                    self.cancel_login();
                }
                self.login.reply(Response::Success);
            }
        }
    }

    fn wait_for_helper(&mut self) {
        if let Some(greeter) = self.login.greeter.as_mut() {
            greeter.waiting = true;
        }
        self.login.flush();
    }

    fn cancel_login(&mut self) {
        if let Some(pid) = self.login.helper_pid {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    }

    fn start_helper(&mut self, username: &str) -> Result<()> {
        let mut child = Command::new(SESSION_HELPER)
            .arg(username)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("start {SESSION_HELPER}"))?;
        let stdout = child.stdout.take().expect("piped");
        self.login.helper = child.stdin.take();
        let pid = child.id();
        self.login.helper_pid = Some(pid);
        self.login.queued.clear();
        self.login.question = false;
        let mut pending = Vec::new();
        self.login
            .handle
            .insert_source(
                Generic::new(stdout, Interest::READ, Mode::Level),
                move |_, stdout, tpd| {
                    let mut chunk = [0u8; 1024];
                    // SAFETY: the pipe is not replaced while registered.
                    let read = unsafe { stdout.get_mut() }.read(&mut chunk)?;
                    if read == 0 {
                        tpd.helper_exited(pid);
                        return Ok(PostAction::Remove);
                    }
                    pending.extend_from_slice(&chunk[..read]);
                    while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                        let line = String::from_utf8_lossy(&pending[..end]).into_owned();
                        pending.drain(..=end);
                        tpd.helper_line(pid, &line);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| e.error)?;
        info!("login: {username}");
        Ok(())
    }

    /// A line from helper `pid`; lines from a helper whose attempt already ended are ignored.
    fn helper_line(&mut self, pid: u32, line: &str) {
        let login = &mut self.login;
        if login.helper_pid != Some(pid) {
            return;
        }
        let Some(response) = helper_response(line, login.phase) else {
            warn!("tpd-session: unexpected {line:?}");
            return;
        };
        if let Response::AuthMessage { auth_message_type, .. } = &response {
            login.question = matches!(auth_message_type, AuthMessageType::Secret | AuthMessageType::Visible);
        }
        let word = line.split(' ').next();
        match word {
            Some("authenticated") => login.phase = Phase::Authenticated,
            Some("started") => {
                let uid = line.split(' ').nth(1).and_then(|uid| uid.parse().ok()).unwrap_or(0);
                login.phase = Phase::Running { uid };
            }
            _ => {}
        }
        if word == Some("failed") {
            warn!("tpd-session: {line}");
            // A running session's helper failed while closing: its exit ends the session.
            if matches!(login.phase, Phase::Running { .. }) {
                return;
            }
        }
        login.queued.push_back(response);
        login.flush();
        match (word, self.login.phase) {
            (Some("started"), Phase::Running { uid }) => self.session_started(uid),
            // The attempt is over (greetd semantics): the greeter may create the next session
            // right away, while this helper is still exiting.
            (Some("failed"), _) => {
                self.login.helper = None;
                self.login.helper_pid = None;
                self.login.phase = Phase::Idle;
                self.login.question = false;
            }
            _ => {}
        }
    }

    fn session_started(&mut self, uid: u32) {
        info!("session started for uid {uid}");
        if let Err(error) = self.hand_runtime_to(uid) {
            warn!("runtime directory: {error:#}");
        }
        for command in self.config.autostart.clone() {
            self.spawn(&command);
        }
        let command = std::mem::take(&mut self.login.command);
        if !command.is_empty() {
            self.spawn(&command.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
        }
    }

    fn helper_exited(&mut self, pid: u32) {
        if self.login.helper_pid != Some(pid) {
            return;
        }
        let was = self.login.phase;
        self.login.helper = None;
        self.login.helper_pid = None;
        self.login.phase = Phase::Idle;
        self.login.queued.clear();
        if self.login.greeter.as_ref().is_some_and(|g| g.waiting) {
            self.login.reply(error("the session helper exited"));
        }
        if matches!(was, Phase::Running { .. } | Phase::Starting) {
            info!("session ended");
            self.vm_session_ended();
            self.close_windows();
            if let Err(error) = self.hand_runtime_to(0) {
                warn!("runtime directory: {error:#}");
            }
            self.start_greeter();
        }
    }

    /// The Wayland socket belongs to whoever is logged in (root while the greeter runs).
    fn hand_runtime_to(&self, uid: u32) -> Result<()> {
        let runtime = std::env::var("XDG_RUNTIME_DIR")?;
        let socket = format!("{runtime}/{}", self.socket_name);
        for path in [runtime.clone(), socket.clone(), format!("{socket}.lock")] {
            std::os::unix::fs::chown(&path, Some(uid), None).with_context(|| format!("chown {path}"))?;
        }
        Ok(())
    }

    /// Starts `command` with /bin/sh in the user's session; nothing runs without one.
    pub fn spawn(&mut self, command: &str) {
        if !self.login.session_running() {
            warn!("no session: not starting {command:?}");
            return;
        }
        if command.contains('\n') {
            warn!("commands are one line: not starting {command:?}");
            return;
        }
        info!("spawn: {command}");
        self.login.send(&format!("spawn {command}"));
    }

    /// Ctrl+Alt+Backspace: closing the agent's input stops the session's programs and logs out.
    pub fn logout(&mut self) {
        if self.login.session_running() {
            info!("logout");
            self.login.helper = None;
        }
    }

    /// Runs the greeter as `nobody`, connected to tpd through an inherited socket (WAYLAND_SOCKET)
    /// and to the login through GREETD_SOCK. Its output goes to tpd's log; when it exits without
    /// a session it starts again.
    pub fn start_greeter(&mut self) {
        if let Err(error) = self.try_start_greeter() {
            warn!("greeter: {error:#}");
            self.restart_greeter_later();
        }
    }

    fn try_start_greeter(&mut self) -> Result<()> {
        let (server, client) = UnixStream::pair()?;
        self.display.insert_client(server, Arc::new(ClientState::default()))?;
        let (output, output_writer) = std::io::pipe()?;
        let errors: OwnedFd = output_writer.try_clone()?.into();
        let client_fd = client.as_raw_fd();
        let mut command = Command::new(&self.config.greeter);
        command
            .env_clear()
            .env("WAYLAND_SOCKET", "3")
            .env("GREETD_SOCK", GREETD_SOCKET)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(output_writer)
            .stderr(errors)
            .current_dir("/");
        // SAFETY: only async-signal-safe system calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // dup2 clears close-on-exec; fd 3 itself needs fcntl.
                let moved = if client_fd == 3 {
                    libc::fcntl(3, libc::F_SETFD, 0)
                } else {
                    libc::dup2(client_fd, 3)
                };
                if moved == -1
                    || libc::setgroups(0, std::ptr::null()) == -1
                    || libc::setgid(GREETER_ID) == -1
                    || libc::setuid(GREETER_ID) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        command
            .spawn()
            .with_context(|| format!("start {}", self.config.greeter))?;
        drop(client);
        log_output(&self.login.handle, "greeter", output, |tpd| {
            if !matches!(tpd.login.phase, Phase::Starting | Phase::Running { .. }) {
                warn!("greeter exited without a login");
                tpd.restart_greeter_later();
            }
        })?;
        info!("greeter started: {}", self.config.greeter);
        Ok(())
    }

    fn restart_greeter_later(&mut self) {
        let timer = Timer::from_duration(Duration::from_secs(1));
        let result = self.login.handle.insert_source(timer, |_, _, tpd| {
            tpd.start_greeter();
            TimeoutAction::Drop
        });
        if let Err(error) = result {
            warn!("greeter restart: {}", error.error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_split_from_a_stream() {
        let request = serde_json::to_vec(&Request::CreateSession {
            username: "emiel".into(),
        })
        .unwrap();
        let mut buffer = (request.len() as u32).to_ne_bytes().to_vec();
        buffer.extend_from_slice(&request);
        buffer.extend_from_slice(&[7, 0]);
        let frame = take_frame(&mut buffer).expect("one whole frame");
        assert!(
            matches!(serde_json::from_slice(&frame).unwrap(), Request::CreateSession { username } if username == "emiel")
        );
        assert_eq!(buffer, [7, 0]);
        assert!(take_frame(&mut buffer).is_none(), "a partial frame waits for more data");
    }

    #[test]
    fn helper_lines_map_to_greetd_responses() {
        let secret = helper_response("secret Password:", Phase::Authenticating).unwrap();
        assert!(
            matches!(secret, Response::AuthMessage { auth_message_type: AuthMessageType::Secret, auth_message } if auth_message == "Password:")
        );
        let failed = helper_response("failed authentication: authentication error", Phase::Authenticating).unwrap();
        assert!(matches!(
            failed,
            Response::Error {
                error_type: ErrorType::AuthError,
                ..
            }
        ));
        let start_failed = helper_response("failed session: denied", Phase::Starting).unwrap();
        assert!(matches!(
            start_failed,
            Response::Error {
                error_type: ErrorType::Error,
                ..
            }
        ));
        assert!(matches!(
            helper_response("started 502", Phase::Starting),
            Some(Response::Success)
        ));
        assert!(helper_response("bogus", Phase::Idle).is_none());
    }

    #[test]
    fn session_commands_are_quoted_for_the_shell() {
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote("a b"), "'a b'");
    }
}
