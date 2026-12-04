//! OpenPAM (libpam on macOS) with a conversation that relays prompts over stdin/stdout lines.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use anyhow::{Result, bail};

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 6;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
pub const PAM_ESTABLISH_CRED: c_int = 0x1;
pub const PAM_DELETE_CRED: c_int = 0x2;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

#[repr(C)]
struct PamConv {
    conv: extern "C" fn(c_int, *mut *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int,
    appdata: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(service: *const c_char, user: *const c_char, conv: *const PamConv, handle: *mut *mut c_void) -> c_int;
    fn pam_authenticate(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_acct_mgmt(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_setcred(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_open_session(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_close_session(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_end(handle: *mut c_void, status: c_int) -> c_int;
    fn pam_strerror(handle: *mut c_void, error: c_int) -> *const c_char;
}

/// What the conversation keeps: the last secret answer unlocks the login keychain.
#[derive(Default)]
struct Conversation {
    secret: Option<String>,
}

/// One protocol line out, and for prompts one `response <text>` line back (`cancel` aborts).
fn ask(style: c_int, text: &str, conversation: &mut Conversation) -> Result<Option<String>, c_int> {
    let kind = match style {
        PAM_PROMPT_ECHO_OFF => "secret",
        PAM_PROMPT_ECHO_ON => "visible",
        PAM_ERROR_MSG => "error",
        PAM_TEXT_INFO => "info",
        _ => return Err(PAM_CONV_ERR),
    };
    crate::send(&format!("{kind} {}", text.trim_end()));
    if style == PAM_ERROR_MSG || style == PAM_TEXT_INFO {
        return Ok(None);
    }
    let Some(line) = crate::read_line() else {
        return Err(PAM_CONV_ERR);
    };
    let Some(answer) = line.strip_prefix("response ") else {
        return Err(PAM_CONV_ERR);
    };
    if style == PAM_PROMPT_ECHO_OFF {
        conversation.secret = Some(answer.to_owned());
    }
    Ok(Some(answer.to_owned()))
}

extern "C" fn converse(
    count: c_int,
    messages: *mut *const PamMessage,
    responses: *mut *mut PamResponse,
    appdata: *mut c_void,
) -> c_int {
    let conversation = unsafe { &mut *(appdata as *mut Conversation) };
    let count = count as usize;
    // PAM frees the array and every answer with free(3).
    let replies = unsafe { libc::calloc(count, size_of::<PamResponse>()) as *mut PamResponse };
    if replies.is_null() {
        return PAM_BUF_ERR;
    }
    for index in 0..count {
        // OpenPAM passes an array of pointers to messages.
        let message = unsafe { &**messages.add(index) };
        let text = unsafe { CStr::from_ptr(message.msg) }.to_string_lossy();
        match ask(message.msg_style, &text, conversation) {
            Ok(Some(answer)) => {
                let answer = CString::new(answer).unwrap_or_default();
                unsafe { (*replies.add(index)).resp = libc::strdup(answer.as_ptr()) };
            }
            Ok(None) => {}
            Err(code) => {
                for done in 0..index {
                    unsafe { libc::free((*replies.add(done)).resp as *mut c_void) };
                }
                unsafe { libc::free(replies as *mut c_void) };
                return code;
            }
        }
    }
    unsafe { *responses = replies };
    PAM_SUCCESS
}

/// A PAM transaction for service `tpd` (/etc/pam.d/tpd).
pub struct Pam {
    handle: *mut c_void,
    conversation: Box<Conversation>,
    _conv: Box<PamConv>,
    status: c_int,
}

impl Pam {
    pub fn start(user: &str) -> Result<Self> {
        let mut conversation = Box::<Conversation>::default();
        let conv = Box::new(PamConv {
            conv: converse,
            appdata: &mut *conversation as *mut Conversation as *mut c_void,
        });
        let mut handle = std::ptr::null_mut();
        let service = CString::new("tpd")?;
        let user = CString::new(user)?;
        let status = unsafe { pam_start(service.as_ptr(), user.as_ptr(), &*conv, &mut handle) };
        if status != PAM_SUCCESS {
            bail!("pam_start: {status}");
        }
        Ok(Self {
            handle,
            conversation,
            _conv: conv,
            status,
        })
    }

    fn check(&mut self, what: &str, status: c_int) -> Result<()> {
        self.status = status;
        if status == PAM_SUCCESS {
            return Ok(());
        }
        let message = unsafe { CStr::from_ptr(pam_strerror(self.handle, status)) }.to_string_lossy();
        bail!("{what}: {message}")
    }

    /// Authentication and account checks (expired accounts, nologin).
    pub fn authenticate(&mut self) -> Result<()> {
        let status = unsafe { pam_authenticate(self.handle, 0) };
        self.check("authentication", status)?;
        let status = unsafe { pam_acct_mgmt(self.handle, 0) };
        self.check("account", status)
    }

    pub fn setcred(&mut self, flags: c_int) -> Result<()> {
        let status = unsafe { pam_setcred(self.handle, flags) };
        self.check("credentials", status)
    }

    /// pam_launchd attaches the caller's audit session to the user's launchd domain.
    pub fn open_session(&mut self) -> Result<()> {
        let status = unsafe { pam_open_session(self.handle, 0) };
        self.check("session", status)
    }

    pub fn close_session(&mut self) -> Result<()> {
        let status = unsafe { pam_close_session(self.handle, 0) };
        self.check("close session", status)
    }

    /// The password the user answered with, taken out of the transaction.
    pub fn take_secret(&mut self) -> Option<String> {
        self.conversation.secret.take()
    }
}

impl Drop for Pam {
    fn drop(&mut self) {
        unsafe { pam_end(self.handle, self.status) };
    }
}
