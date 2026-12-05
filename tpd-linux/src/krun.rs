//! The parts of libkrun's C API (libkrun.h, 1.19) that tpd-linux uses.

use std::ffi::{CString, c_char, c_void};

use anyhow::{Result, bail, ensure};

unsafe extern "C" {
    fn krun_init_log(target_fd: i32, level: u32, style: u32, options: u32) -> i32;
    fn krun_create_ctx() -> i32;
    fn krun_set_vm_config(ctx: u32, num_vcpus: u8, ram_mib: u32) -> i32;
    fn krun_set_root(ctx: u32, root_path: *const c_char) -> i32;
    fn krun_add_disk(ctx: u32, block_id: *const c_char, disk_path: *const c_char, read_only: bool) -> i32;
    fn krun_add_virtiofs3(ctx: u32, tag: *const c_char, path: *const c_char, shm_size: u64, read_only: bool) -> i32;
    fn krun_set_root_disk_remount(
        ctx: u32,
        device: *const c_char,
        fstype: *const c_char,
        options: *const c_char,
    ) -> i32;
    fn krun_set_exec(ctx: u32, exec_path: *const c_char, argv: *const *const c_char, envp: *const *const c_char)
    -> i32;
    fn krun_add_vsock_port2(ctx: u32, port: u32, filepath: *const c_char, listen: bool) -> i32;
    fn krun_set_console_output(ctx: u32, filepath: *const c_char) -> i32;
    fn krun_set_gpu_options2(ctx: u32, virgl_flags: u32, shm_size: u64) -> i32;
    fn krun_set_display_backend(ctx: u32, backend: *const DisplayBackend, backend_size: usize) -> i32;
    fn krun_add_display(ctx: u32, width: u32, height: u32) -> i32;
    fn krun_display_set_dpi(ctx: u32, display_id: u32, dpi: u32) -> i32;
    fn krun_add_input_device(
        ctx: u32,
        config: *const InputConfig,
        config_size: usize,
        events: *const InputEventProvider,
        events_size: usize,
    ) -> i32;
    fn krun_start_enter(ctx: u32) -> i32;
}

/// `create` of every libkrun backend: writes the instance, then returns 0 or a negative error.
type CreateFn =
    Option<unsafe extern "C" fn(instance: *mut *mut c_void, userdata: *const c_void, reserved: *const c_void) -> i32>;

/// `create` for backends whose instance exists before libkrun asks for it: the instance is the
/// `create_userdata`.
pub unsafe extern "C" fn adopt_userdata(instance: *mut *mut c_void, userdata: *const c_void, _: *const c_void) -> i32 {
    // SAFETY: libkrun passes a valid out pointer.
    unsafe { *instance = userdata.cast_mut() };
    0
}

// libkrun_display.h. The vtable union has one member, so it is that member here.

pub const DISPLAY_FEATURE_BASIC_FRAMEBUFFER: u64 = 1;
pub const DISPLAY_FEATURE_METAL_TEXTURE: u64 = 2;
pub const DISPLAY_ERR_INTERNAL: i32 = -1;
pub const DISPLAY_ERR_INVALID_SCANOUT_ID: i32 = -3;
pub const DISPLAY_ERR_INVALID_PARAM: i32 = -4;
pub const DISPLAY_FORMAT_B8G8R8A8_UNORM: u32 = 1;
pub const DISPLAY_FORMAT_B8G8R8X8_UNORM: u32 = 2;

#[repr(C)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
pub struct DisplayVtable {
    pub destroy: Option<unsafe extern "C" fn(instance: *mut c_void) -> i32>,
    pub disable_scanout: Option<unsafe extern "C" fn(instance: *mut c_void, scanout_id: u32) -> i32>,
    pub configure_scanout: Option<
        unsafe extern "C" fn(
            instance: *mut c_void,
            scanout_id: u32,
            display_width: u32,
            display_height: u32,
            width: u32,
            height: u32,
            format: u32,
        ) -> i32,
    >,
    pub alloc_frame: Option<
        unsafe extern "C" fn(
            instance: *mut c_void,
            scanout_id: u32,
            buffer: *mut *mut u8,
            buffer_size: *mut usize,
        ) -> i32,
    >,
    pub present_frame:
        Option<unsafe extern "C" fn(instance: *mut c_void, scanout_id: u32, frame_id: u32, damage: *const Rect) -> i32>,
    /// An `id<MTLTexture>` (borrowed) of the scanout size, BGRA8Unorm; METAL_TEXTURE only.
    pub present_texture: Option<
        unsafe extern "C" fn(instance: *mut c_void, scanout_id: u32, texture: *mut c_void, damage: *const Rect) -> i32,
    >,
}

#[repr(C)]
pub struct DisplayBackend {
    pub features: u64,
    pub create_userdata: *const c_void,
    pub create: CreateFn,
    pub vtable: DisplayVtable,
}

// libkrun_input.h

pub const INPUT_CONFIG_FEATURE_QUERY: u64 = 1;
pub const INPUT_EVENT_PROVIDER_FEATURE_QUEUE: u64 = 1;
pub const INPUT_ERR_INVALID_PARAM: i32 = -4;

/// A Linux input event as virtio-input carries it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub type_: u16,
    pub code: u16,
    pub value: u32,
}

#[repr(C)]
pub struct InputDeviceIds {
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

#[repr(C)]
pub struct InputAbsInfo {
    pub min: u32,
    pub max: u32,
    pub fuzz: u32,
    pub flat: u32,
    pub res: u32,
}

#[repr(C)]
pub struct InputConfigVtable {
    pub destroy: Option<unsafe extern "C" fn(instance: *mut c_void) -> i32>,
    pub query_device_name:
        Option<unsafe extern "C" fn(instance: *mut c_void, name_buf: *mut u8, name_buf_len: usize) -> i32>,
    pub query_serial_name:
        Option<unsafe extern "C" fn(instance: *mut c_void, name_buf: *mut u8, name_buf_len: usize) -> i32>,
    pub query_device_ids: Option<unsafe extern "C" fn(instance: *mut c_void, ids: *mut InputDeviceIds) -> i32>,
    pub query_event_capabilities: Option<
        unsafe extern "C" fn(instance: *mut c_void, event_type: u8, bitmap_buf: *mut u8, bitmap_buf_len: usize) -> i32,
    >,
    pub query_abs_info:
        Option<unsafe extern "C" fn(instance: *mut c_void, abs_axis: u8, abs_info: *mut InputAbsInfo) -> i32>,
    pub query_properties:
        Option<unsafe extern "C" fn(instance: *mut c_void, bitmap_buf: *mut u8, bitmap_buf_len: usize) -> i32>,
}

#[repr(C)]
pub struct InputConfig {
    pub features: u64,
    pub create_userdata: *const c_void,
    pub create: CreateFn,
    pub vtable: InputConfigVtable,
}

#[repr(C)]
pub struct InputEventProviderVtable {
    pub destroy: Option<unsafe extern "C" fn(instance: *mut c_void) -> i32>,
    pub get_ready_efd: Option<unsafe extern "C" fn(instance: *mut c_void) -> i32>,
    pub next_event: Option<unsafe extern "C" fn(instance: *mut c_void, out_event: *mut InputEvent) -> i32>,
}

#[repr(C)]
pub struct InputEventProvider {
    pub features: u64,
    pub create_userdata: *const c_void,
    pub create: CreateFn,
    pub vtable: InputEventProviderVtable,
}

fn check(what: &str, result: i32) -> Result<()> {
    if result < 0 {
        bail!("{what}: {}", std::io::Error::from_raw_os_error(-result));
    }
    Ok(())
}

fn c(text: &str) -> CString {
    CString::new(text).expect("no NUL in libkrun arguments")
}

/// A microVM configuration; `start` turns this process into the VM.
pub struct Vm {
    ctx: u32,
}

impl Vm {
    pub fn new(cpus: u8, ram_mib: u32) -> Result<Self> {
        // Warnings and errors from the VMM and its devices (the GPU included) to stderr; RUST_LOG
        // overrides the level.
        const KRUN_LOG_TARGET_DEFAULT: i32 = -1;
        const KRUN_LOG_LEVEL_WARN: u32 = 2;
        const KRUN_LOG_STYLE_NEVER: u32 = 2;
        check("krun_init_log", unsafe {
            krun_init_log(KRUN_LOG_TARGET_DEFAULT, KRUN_LOG_LEVEL_WARN, KRUN_LOG_STYLE_NEVER, 0)
        })?;
        let ctx = unsafe { krun_create_ctx() };
        check("krun_create_ctx", ctx)?;
        let vm = Self { ctx: ctx as u32 };
        check("krun_set_vm_config", unsafe {
            krun_set_vm_config(vm.ctx, cpus, ram_mib)
        })?;
        Ok(vm)
    }

    /// Root filesystem: a host directory over virtiofs.
    pub fn root_dir(&self, path: &str) -> Result<()> {
        check("krun_set_root", unsafe { krun_set_root(self.ctx, c(path).as_ptr()) })
    }

    /// A raw disk; the first one added is /dev/vda.
    pub fn disk(&self, id: &str, path: &str) -> Result<()> {
        check("krun_add_disk", unsafe {
            krun_add_disk(self.ctx, c(id).as_ptr(), c(path).as_ptr(), false)
        })
    }

    /// A read-only host directory the guest mounts by `tag` (virtiofs), without a DAX window.
    pub fn share(&self, tag: &str, path: &str) -> Result<()> {
        check("krun_add_virtiofs3", unsafe {
            krun_add_virtiofs3(self.ctx, c(tag).as_ptr(), c(path).as_ptr(), 0, true)
        })
    }

    /// A virtio-gpu device: Venus (Vulkan) only, executed on the host GPU by virglrenderer on
    /// KosmicKrisp (scripts/build-kosmickrisp.sh), which has what Zink needs for OpenGL and
    /// MoltenVK lacks (nullDescriptor, logicOp). virglrenderer runs Venus in its render server
    /// (a thread of this process on macOS). libkrun never polls it, so each context's fences are
    /// retired by a sync thread the render server wakes (thread sync, async fence callbacks).
    /// `window` is the host-visible window in bytes (guest address space, not reserved memory).
    pub fn gpu_venus(&self, window: u64) -> Result<()> {
        const VIRGLRENDERER_THREAD_SYNC: u32 = 1 << 1;
        const VIRGLRENDERER_VENUS: u32 = 1 << 6;
        const VIRGLRENDERER_NO_VIRGL: u32 = 1 << 7;
        const VIRGLRENDERER_USE_ASYNC_FENCE_CB: u32 = 1 << 8;
        const VIRGLRENDERER_RENDER_SERVER: u32 = 1 << 9;
        const KOSMICKRISP_ICD: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../.deps/kosmickrisp/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json"
        );
        ensure!(
            std::path::Path::new(KOSMICKRISP_ICD).exists(),
            "no KosmicKrisp ({KOSMICKRISP_ICD}): scripts/build-kosmickrisp.sh"
        );
        // SAFETY: called while configuring the VM, before libkrun or anything else starts a
        // thread; virglrenderer's Vulkan loader reads these when the VM starts. Custom border
        // colors are one of Zink's base requirements.
        unsafe {
            std::env::set_var("VK_DRIVER_FILES", KOSMICKRISP_ICD);
            std::env::set_var("MESA_KK_EXPERIMENTAL", "custom_border");
        }
        check("krun_set_gpu_options2", unsafe {
            krun_set_gpu_options2(
                self.ctx,
                VIRGLRENDERER_VENUS
                    | VIRGLRENDERER_NO_VIRGL
                    | VIRGLRENDERER_THREAD_SYNC
                    | VIRGLRENDERER_USE_ASYNC_FENCE_CB
                    | VIRGLRENDERER_RENDER_SERVER,
                window,
            )
        })
    }

    /// Boots libkrun's init from its built-in root, then switches to `device` as root.
    pub fn root_disk_remount(&self, device: &str, fstype: &str) -> Result<()> {
        check("krun_set_root_disk_remount", unsafe {
            krun_set_root_disk_remount(self.ctx, c(device).as_ptr(), c(fstype).as_ptr(), std::ptr::null())
        })
    }

    pub fn exec(&self, path: &str, args: &[&str], env: &[&str]) -> Result<()> {
        let args: Vec<CString> = args.iter().map(|a| c(a)).collect();
        let env: Vec<CString> = env.iter().map(|e| c(e)).collect();
        let mut argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let mut envp: Vec<*const c_char> = env.iter().map(|e| e.as_ptr()).collect();
        envp.push(std::ptr::null());
        check("krun_set_exec", unsafe {
            krun_set_exec(self.ctx, c(path).as_ptr(), argv.as_ptr(), envp.as_ptr())
        })
    }

    /// Guest connections to vsock `port` reach the host unix socket at `path` (`listen` false), or
    /// host connections to `path` reach a guest listener on `port` (`listen` true).
    pub fn vsock_port(&self, port: u32, path: &str, listen: bool) -> Result<()> {
        check("krun_add_vsock_port2", unsafe {
            krun_add_vsock_port2(self.ctx, port, c(path).as_ptr(), listen)
        })
    }

    pub fn console_output(&self, path: &str) -> Result<()> {
        check("krun_set_console_output", unsafe {
            krun_set_console_output(self.ctx, c(path).as_ptr())
        })
    }

    /// A virtio-gpu display of `width`x`height` pixels at `dpi`, shown by `backend` (which libkrun
    /// copies, but whose `create_userdata` must outlive the VM).
    pub fn display(&self, width: u32, height: u32, dpi: u32, backend: &DisplayBackend) -> Result<()> {
        let id = unsafe { krun_add_display(self.ctx, width, height) };
        check("krun_add_display", id)?;
        check("krun_display_set_dpi", unsafe {
            krun_display_set_dpi(self.ctx, id as u32, dpi)
        })?;
        check("krun_set_display_backend", unsafe {
            krun_set_display_backend(self.ctx, backend, size_of::<DisplayBackend>())
        })
    }

    /// A virtio-input device: `config` describes it, `events` delivers its events (both copied by
    /// libkrun; their `create_userdata` must outlive the VM).
    pub fn input_device(&self, config: &InputConfig, events: &InputEventProvider) -> Result<()> {
        check("krun_add_input_device", unsafe {
            krun_add_input_device(
                self.ctx,
                config,
                size_of::<InputConfig>(),
                events,
                size_of::<InputEventProvider>(),
            )
        })
    }

    /// Runs the VM in this process; exits the process with the workload's status when it ends.
    /// The process must have been started through `ensure_kernel_on_path`.
    pub fn start(self) -> Result<std::convert::Infallible> {
        let result = unsafe { krun_start_enter(self.ctx) };
        check("krun_start_enter", result)?;
        bail!("krun_start_enter returned {result}")
    }
}

/// libkrun `dlopen`s its guest kernel library by bare name ("libkrunfw.5.dylib"); dyld resolves
/// bare names through DYLD_FALLBACK_LIBRARY_PATH, which it reads at process start. Re-executes
/// this process with Homebrew's lib directory on that path unless it is there already.
pub fn ensure_kernel_on_path() -> Result<()> {
    const VAR: &str = "DYLD_FALLBACK_LIBRARY_PATH";
    let dir = std::env::var("LIBKRUNFW_DIR").unwrap_or_else(|_| "/opt/homebrew/opt/libkrunfw/lib".into());
    let current = std::env::var(VAR).unwrap_or_default();
    if current.split(':').any(|entry| entry == dir) {
        return Ok(());
    }
    ensure!(
        std::path::Path::new(&dir).join("libkrunfw.5.dylib").exists(),
        "no libkrunfw in {dir}: brew install libkrunfw"
    );
    let value = if current.is_empty() {
        format!("{dir}:/usr/local/lib:/usr/lib")
    } else {
        format!("{dir}:{current}")
    };
    let error = std::os::unix::process::CommandExt::exec(
        std::process::Command::new(std::env::current_exe()?)
            .args(std::env::args_os().skip(1))
            .env(VAR, value),
    );
    bail!("re-exec with {VAR}: {error}")
}
