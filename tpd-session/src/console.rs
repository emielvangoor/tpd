//! Publishes the console user the way loginwindow does (State:/Users/ConsoleUser through
//! configd's SCDynamicStoreSetConsoleInformation). Daemons such as audiomxd target the console
//! user's session and busy-loop without one. configd accepts the write only from processes
//! entitled to the key (tpd-session.entitlements), which AMFI allows an ad-hoc signature to
//! carry only with the `amfi_get_out_of_my_way=1` boot-arg (tpd's machine policy).

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::NonNull;

use anyhow::{Result, anyhow};
use objc2_core_foundation::{CFArray, CFBoolean, CFMutableDictionary, CFNumber, CFRetained, CFString, CFType};

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCreate(
        allocator: *const c_void,
        name: NonNull<CFString>,
        callout: *const c_void,
        context: *const c_void,
    ) -> Option<NonNull<CFType>>;
    /// SPI (configd's SCDConsoleUser.c); a NULL user clears the console.
    fn SCDynamicStoreSetConsoleInformation(
        store: NonNull<CFType>,
        user: *const c_char,
        uid: libc::uid_t,
        gid: libc::gid_t,
        sessions: *const c_void,
    ) -> u8;
    fn SCError() -> i32;
    fn SCErrorString(status: i32) -> *const c_char;
}

fn sc_error(what: &str) -> anyhow::Error {
    let status = unsafe { SCError() };
    let text = unsafe { CStr::from_ptr(SCErrorString(status)) }.to_string_lossy();
    anyhow!("{what}: {text} ({status})")
}

pub struct ConsoleUser<'a> {
    pub name: &'a str,
    pub full_name: &'a str,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub audit_session: i32,
}

fn store() -> Result<CFRetained<CFType>> {
    let name = CFString::from_str("tpd-session");
    let store = unsafe {
        SCDynamicStoreCreate(
            std::ptr::null(),
            CFRetained::as_ptr(&name),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    // Create rule: the reference is ours.
    store
        .map(|store| unsafe { CFRetained::from_raw(store) })
        .ok_or_else(|| sc_error("SCDynamicStoreCreate"))
}

/// The session dictionary loginwindow publishes (keys as `scutil` shows them on an Aqua login).
fn session_info(user: &ConsoleUser) -> CFRetained<CFMutableDictionary<CFString, CFType>> {
    let info = CFMutableDictionary::<CFString, CFType>::empty();
    let set = |key: &str, value: &CFType| info.set(&CFString::from_str(key), value);
    let number = |value: i32| CFNumber::new_i32(value);
    set("kCGSSessionUserNameKey", &CFString::from_str(user.name));
    set("kCGSessionLongUserNameKey", &CFString::from_str(user.full_name));
    set("kCGSSessionUserIDKey", &number(user.uid as i32));
    set("kCGSSessionGroupIDKey", &number(user.gid as i32));
    set("kCGSSessionAuditIDKey", &number(user.audit_session));
    set("kSCSecuritySessionID", &number(user.audit_session));
    set("kCGSSessionIDKey", &number(257));
    set("kCGSSessionOnConsoleKey", CFBoolean::new(true));
    set("kCGSessionLoginDoneKey", CFBoolean::new(true));
    set("kCGSSessionLoginwindowSafeLogin", CFBoolean::new(false));
    set("kCGSSessionSystemSafeBoot", CFBoolean::new(false));
    info
}

pub fn publish(user: &ConsoleUser) -> Result<()> {
    let store = store()?;
    let info = session_info(user);
    let sessions = CFArray::<CFType>::from_objects(&[info.as_ref()]);
    let name = CString::new(user.name)?;
    let sessions = CFRetained::as_ptr(&sessions).as_ptr() as *const c_void;
    let ok = unsafe {
        SCDynamicStoreSetConsoleInformation(CFRetained::as_ptr(&store), name.as_ptr(), user.uid, user.gid, sessions)
    };
    if ok == 0 {
        return Err(sc_error("SCDynamicStoreSetConsoleInformation"));
    }
    Ok(())
}

pub fn clear() -> Result<()> {
    let store = store()?;
    let ok = unsafe {
        SCDynamicStoreSetConsoleInformation(CFRetained::as_ptr(&store), std::ptr::null(), 0, 0, std::ptr::null())
    };
    if ok == 0 {
        return Err(sc_error("clearing the console user"));
    }
    Ok(())
}
