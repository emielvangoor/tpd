//! The user's login keychain, as loginwindow handles it: unlocked with the login password, or
//! created with it on the first login.

use std::ffi::{CString, c_char, c_void};
use std::ptr::NonNull;

use anyhow::{Result, bail};
use objc2_core_foundation::{CFArray, CFRetained, CFType};

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainOpen(path: *const c_char, keychain: *mut Option<NonNull<CFType>>) -> i32;
    fn SecKeychainCreate(
        path: *const c_char,
        length: u32,
        password: *const c_void,
        prompt: u8,
        access: *const c_void,
        keychain: *mut Option<NonNull<CFType>>,
    ) -> i32;
    fn SecKeychainUnlock(keychain: NonNull<CFType>, length: u32, password: *const c_void, use_password: u8) -> i32;
    fn SecKeychainSetDefault(keychain: NonNull<CFType>) -> i32;
    fn SecKeychainCopySearchList(list: *mut Option<NonNull<CFArray>>) -> i32;
    fn SecKeychainSetSearchList(list: NonNull<CFArray>) -> i32;
}

fn check(what: &str, status: i32) -> Result<()> {
    if status != 0 {
        bail!("{what}: OSStatus {status}");
    }
    Ok(())
}

/// Takes ownership of a keychain reference returned under the create rule.
fn owned(keychain: Option<NonNull<CFType>>) -> Result<CFRetained<CFType>> {
    let Some(keychain) = keychain else {
        bail!("no keychain returned");
    };
    Ok(unsafe { CFRetained::from_raw(keychain) })
}

/// What happened to the login keychain.
pub enum Outcome {
    Unlocked,
    Created,
}

/// Runs as the user, in the user's session.
pub fn login(home: &str, password: &str) -> Result<Outcome> {
    let path = format!("{home}/Library/Keychains/login.keychain-db");
    let c_path = CString::new(path.as_str())?;
    let (pointer, length) = (password.as_ptr() as *const c_void, password.len() as u32);
    if std::path::Path::new(&path).exists() {
        let mut keychain = None;
        check("SecKeychainOpen", unsafe {
            SecKeychainOpen(c_path.as_ptr(), &mut keychain)
        })?;
        let keychain = owned(keychain)?;
        check("SecKeychainUnlock", unsafe {
            SecKeychainUnlock(CFRetained::as_ptr(&keychain), length, pointer, 1)
        })?;
        return Ok(Outcome::Unlocked);
    }
    // SecKeychainCreate wants the path without the "-db" suffix it adds itself.
    let c_create = CString::new(format!("{home}/Library/Keychains/login.keychain"))?;
    let mut keychain = None;
    check("SecKeychainCreate", unsafe {
        SecKeychainCreate(c_create.as_ptr(), length, pointer, 0, std::ptr::null(), &mut keychain)
    })?;
    let keychain = owned(keychain)?;
    check("SecKeychainSetDefault", unsafe {
        SecKeychainSetDefault(CFRetained::as_ptr(&keychain))
    })?;
    let mut list = None;
    check("SecKeychainCopySearchList", unsafe {
        SecKeychainCopySearchList(&mut list)
    })?;
    let empty = list
        .map(|list| unsafe { CFRetained::from_raw(list) })
        .is_none_or(|list| list.is_empty());
    if empty {
        let list = CFArray::<CFType>::from_objects(&[&*keychain]);
        let list = CFRetained::as_ptr(&list).cast::<CFArray>();
        check("SecKeychainSetSearchList", unsafe { SecKeychainSetSearchList(list) })?;
    }
    Ok(Outcome::Created)
}
