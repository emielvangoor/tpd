//! The parts of libxpc the protocol uses, with one owning wrapper for XPC objects.

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::NonNull;

use block2::{Block, RcBlock};
use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;

pub type Raw = *mut c_void;

/// An opaque XPC type or global object: only its address is used.
#[repr(C)]
pub struct Opaque {
    _private: [u8; 0],
}

#[link(name = "System")]
unsafe extern "C" {
    static _xpc_type_connection: Opaque;
    static _xpc_type_dictionary: Opaque;

    fn xpc_retain(object: Raw) -> Raw;
    fn xpc_release(object: Raw);
    fn xpc_get_type(object: Raw) -> *const Opaque;

    fn xpc_connection_create(name: *const c_char, queue: Raw) -> Raw;
    fn xpc_connection_create_mach_service(name: *const c_char, queue: Raw, flags: u64) -> Raw;
    fn xpc_connection_create_from_endpoint(endpoint: Raw) -> Raw;
    fn xpc_endpoint_create(connection: Raw) -> Raw;
    fn xpc_connection_set_event_handler(connection: Raw, handler: &Block<dyn Fn(Raw)>);
    fn xpc_connection_resume(connection: Raw);
    fn xpc_connection_cancel(connection: Raw);
    fn xpc_connection_send_message(connection: Raw, message: Raw);
    fn xpc_connection_send_message_with_reply_sync(connection: Raw, message: Raw) -> Raw;
    fn xpc_connection_get_euid(connection: Raw) -> libc::uid_t;

    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Raw, count: usize) -> Raw;
    fn xpc_dictionary_create_reply(original: Raw) -> Raw;
    fn xpc_dictionary_set_string(dictionary: Raw, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_set_int64(dictionary: Raw, key: *const c_char, value: i64);
    fn xpc_dictionary_set_data(dictionary: Raw, key: *const c_char, bytes: *const c_void, length: usize);
    fn xpc_dictionary_set_value(dictionary: Raw, key: *const c_char, value: Raw);
    fn xpc_dictionary_get_string(dictionary: Raw, key: *const c_char) -> *const c_char;
    fn xpc_dictionary_get_int64(dictionary: Raw, key: *const c_char) -> i64;
    fn xpc_dictionary_get_data(dictionary: Raw, key: *const c_char, length: *mut usize) -> *const c_void;
    fn xpc_dictionary_get_value(dictionary: Raw, key: *const c_char) -> Raw;

    fn xpc_array_create(objects: *const Raw, count: usize) -> Raw;
    fn xpc_array_get_count(array: Raw) -> usize;
    fn xpc_array_get_value(array: Raw, index: usize) -> Raw;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreateXPCObject(surface: &IOSurfaceRef) -> Raw;
    fn IOSurfaceLookupFromXPCObject(object: Raw) -> Option<NonNull<IOSurfaceRef>>;
}

const MACH_SERVICE_LISTENER: u64 = 1 << 0;

/// An owned (+1) XPC object. libxpc's objects are thread-safe.
pub struct Object(NonNull<c_void>);

unsafe impl Send for Object {}
unsafe impl Sync for Object {}

impl Drop for Object {
    fn drop(&mut self) {
        unsafe { xpc_release(self.0.as_ptr()) }
    }
}

impl Clone for Object {
    fn clone(&self) -> Self {
        unsafe { xpc_retain(self.0.as_ptr()) };
        Object(self.0)
    }
}

/// What a connection's event handler was given.
pub enum Event {
    Message(Object),
    Connection(Object),
    /// The other side went away or the connection was cancelled.
    Closed,
}

impl Object {
    /// Takes ownership of a +1 reference; None for NULL.
    fn owned(raw: Raw) -> Option<Object> {
        NonNull::new(raw).map(Object)
    }

    /// Retains a borrowed reference.
    fn borrowed(raw: Raw) -> Option<Object> {
        NonNull::new(raw).map(|raw| {
            unsafe { xpc_retain(raw.as_ptr()) };
            Object(raw)
        })
    }

    pub fn raw(&self) -> Raw {
        self.0.as_ptr()
    }

    fn event(raw: Raw) -> Event {
        let kind = unsafe { xpc_get_type(raw) };
        if kind == &raw const _xpc_type_connection {
            Event::Connection(Object::borrowed(raw).expect("XPC passes an object"))
        } else if kind == &raw const _xpc_type_dictionary {
            Event::Message(Object::borrowed(raw).expect("XPC passes an object"))
        } else {
            // An error (XPC_ERROR_CONNECTION_INVALID, _INTERRUPTED, XPC_ERROR_TERMINATION_IMMINENT):
            // the protocol has no use for a connection after any of them.
            Event::Closed
        }
    }
}

/// A connection: a listener (it receives peers) or a peer (it receives messages).
#[derive(Clone)]
pub struct Connection(Object);

impl Connection {
    /// A launchd Mach service this process checked in for (its plist's MachServices).
    pub fn listen(service: &str) -> anyhow::Result<Connection> {
        let name = CString::new(service)?;
        let raw = unsafe { xpc_connection_create_mach_service(name.as_ptr(), std::ptr::null_mut(), MACH_SERVICE_LISTENER) };
        Ok(Connection(Object::owned(raw).ok_or_else(|| anyhow::anyhow!("no listener for {service}"))?))
    }

    /// An anonymous listener, reachable through `endpoint` (in-process clients, tests).
    pub fn anonymous() -> Connection {
        let raw = unsafe { xpc_connection_create(std::ptr::null(), std::ptr::null_mut()) };
        Connection(Object::owned(raw).expect("xpc_connection_create"))
    }

    pub fn endpoint(&self) -> Object {
        Object::owned(unsafe { xpc_endpoint_create(self.0.raw()) }).expect("xpc_endpoint_create")
    }

    /// A connection to a launchd Mach service.
    pub fn to_service(service: &str) -> anyhow::Result<Connection> {
        let name = CString::new(service)?;
        let raw = unsafe { xpc_connection_create_mach_service(name.as_ptr(), std::ptr::null_mut(), 0) };
        Ok(Connection(Object::owned(raw).ok_or_else(|| anyhow::anyhow!("no connection to {service}"))?))
    }

    pub fn to_endpoint(endpoint: &Object) -> Connection {
        let raw = unsafe { xpc_connection_create_from_endpoint(endpoint.raw()) };
        Connection(Object::owned(raw).expect("xpc_connection_create_from_endpoint"))
    }

    /// Wraps a peer connection a listener received.
    pub fn from_object(object: Object) -> Connection {
        Connection(object)
    }

    /// Sets the handler and starts delivery. Handlers of one connection never run concurrently.
    pub fn start(&self, handler: impl Fn(Event) + Send + Sync + 'static) {
        let block = RcBlock::new(move |raw: Raw| handler(Object::event(raw)));
        // XPC copies the block.
        unsafe {
            xpc_connection_set_event_handler(self.0.raw(), &block);
            xpc_connection_resume(self.0.raw());
        }
    }

    pub fn cancel(&self) {
        unsafe { xpc_connection_cancel(self.0.raw()) }
    }

    pub fn send(&self, message: &Object) {
        unsafe { xpc_connection_send_message(self.0.raw(), message.raw()) }
    }

    /// Sends and waits for the reply; None if the connection failed instead.
    pub fn request(&self, message: &Object) -> Option<Object> {
        let reply = Object::owned(unsafe { xpc_connection_send_message_with_reply_sync(self.0.raw(), message.raw()) })?;
        (unsafe { xpc_get_type(reply.raw()) } == &raw const _xpc_type_dictionary).then_some(reply)
    }

    pub fn euid(&self) -> libc::uid_t {
        unsafe { xpc_connection_get_euid(self.0.raw()) }
    }

    pub fn same(&self, other: &Connection) -> bool {
        self.0.raw() == other.0.raw()
    }
}

fn key(key: &CStr) -> *const c_char {
    key.as_ptr()
}

/// A dictionary message under construction or received.
pub struct Dictionary(pub Object);

impl Dictionary {
    pub fn new() -> Dictionary {
        Dictionary(Object::owned(unsafe { xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) }).expect("xpc_dictionary_create"))
    }

    /// The reply to a request; None if the sender wants none.
    pub fn reply_to(request: &Object) -> Option<Dictionary> {
        Object::owned(unsafe { xpc_dictionary_create_reply(request.raw()) }).map(Dictionary)
    }

    pub fn set_str(&self, name: &CStr, value: &CStr) -> &Self {
        unsafe { xpc_dictionary_set_string(self.0.raw(), key(name), value.as_ptr()) };
        self
    }

    pub fn set_i64(&self, name: &CStr, value: i64) -> &Self {
        unsafe { xpc_dictionary_set_int64(self.0.raw(), key(name), value) };
        self
    }

    pub fn set_data(&self, name: &CStr, bytes: &[u8]) -> &Self {
        unsafe { xpc_dictionary_set_data(self.0.raw(), key(name), bytes.as_ptr().cast(), bytes.len()) };
        self
    }

    pub fn set_surfaces(&self, name: &CStr, surfaces: &[CFRetained<IOSurfaceRef>]) -> &Self {
        let objects: Vec<Object> = surfaces
            .iter()
            .map(|surface| Object::owned(unsafe { IOSurfaceCreateXPCObject(surface) }).expect("IOSurfaceCreateXPCObject"))
            .collect();
        let raws: Vec<Raw> = objects.iter().map(Object::raw).collect();
        let array = Object::owned(unsafe { xpc_array_create(raws.as_ptr(), raws.len()) }).expect("xpc_array_create");
        // set_value retains the array.
        unsafe { xpc_dictionary_set_value(self.0.raw(), key(name), array.raw()) };
        self
    }

    pub fn str(&self, name: &CStr) -> Option<&CStr> {
        let value = unsafe { xpc_dictionary_get_string(self.0.raw(), key(name)) };
        (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) })
    }

    /// 0 if absent, as XPC reports it.
    pub fn i64(&self, name: &CStr) -> i64 {
        unsafe { xpc_dictionary_get_int64(self.0.raw(), key(name)) }
    }

    pub fn data(&self, name: &CStr) -> Option<&[u8]> {
        let mut length = 0;
        let bytes = unsafe { xpc_dictionary_get_data(self.0.raw(), key(name), &mut length) };
        (!bytes.is_null()).then(|| unsafe { std::slice::from_raw_parts(bytes.cast::<u8>(), length) })
    }

    pub fn surfaces(&self, name: &CStr) -> Option<Vec<CFRetained<IOSurfaceRef>>> {
        let array = unsafe { xpc_dictionary_get_value(self.0.raw(), key(name)) };
        if array.is_null() {
            return None;
        }
        (0..unsafe { xpc_array_get_count(array) })
            .map(|index| {
                let object = unsafe { xpc_array_get_value(array, index) };
                // Create rule: the lookup returns a +1 reference.
                unsafe { IOSurfaceLookupFromXPCObject(object) }.map(|surface| unsafe { CFRetained::from_raw(surface) })
            })
            .collect()
    }
}
