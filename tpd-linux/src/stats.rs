//! The Mac's figures for the VM's `tpd-stats` (guest/bin/tpd-stats, vsock port 6002): inside
//! the VM `htop` only sees the VM. A thread samples the Mac every second; each connection on the
//! socket gets the latest sample as text.
//!
//! CPU: all cores' ticks (host_processor_info). Memory "used" as Activity Monitor counts it:
//! app memory (anonymous pages less purgeable ones), wired and compressed. The VM: this process's
//! CPU time, which includes its vCPU threads, as a share of one core (as `top` shows it).

use std::ffi::{CString, c_char, c_void};
use std::io::Write;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// One sample, rendered by `report`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sample {
    cores: usize,
    /// Percent of all cores.
    user: f64,
    system: f64,
    load: [f64; 3],
    memory_used: u64,
    memory_compressed: u64,
    memory_total: u64,
    swap_used: u64,
    battery: Option<Battery>,
    /// Percent of one core.
    vm_cpu: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct Battery {
    percent: i32,
    charging: bool,
    on_ac: bool,
    /// Minutes to full (charging) or to empty; None while macOS is still estimating.
    minutes: Option<i32>,
}

/// Starts the sampler and serves samples on a Unix socket at `path` (libkrun connects the guest's
/// vsock port to it).
pub fn serve(path: &Path) -> Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| format!("listen {}", path.display()))?;
    let latest = Arc::new(Mutex::new(Sample::default()));
    std::thread::Builder::new().name("stats-sampler".into()).spawn({
        let latest = latest.clone();
        move || sample_forever(&latest)
    })?;
    std::thread::Builder::new().name("stats".into()).spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let text = report(&latest.lock().expect("sample lock"));
            // The reader may be gone already; nothing to do about it.
            let _ = stream.write_all(text.as_bytes());
        }
    })?;
    Ok(())
}

fn sample_forever(latest: &Mutex<Sample>) {
    let mut previous_ticks = cpu_ticks().unwrap_or_default();
    let mut previous_vm = (process_cpu_seconds(), Instant::now());
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let ticks = cpu_ticks().unwrap_or_default();
        let (user, system) = cpu_percent(&previous_ticks, &ticks);
        let vm = (process_cpu_seconds(), Instant::now());
        let vm_cpu = 100.0 * (vm.0 - previous_vm.0) / (vm.1 - previous_vm.1).as_secs_f64();
        let (memory_used, memory_compressed) = memory().unwrap_or_default();
        *latest.lock().expect("sample lock") = Sample {
            cores: ticks.len(),
            user,
            system,
            load: load_average(),
            memory_used,
            memory_compressed,
            memory_total: crate::host_memory().unwrap_or_default(),
            swap_used: swap_used().unwrap_or_default(),
            battery: battery(),
            vm_cpu,
        };
        previous_ticks = ticks;
        previous_vm = vm;
    }
}

/// [user, system, idle, nice] ticks per core.
type Ticks = Vec<[u64; 4]>;

/// The share of all cores' time spent in user (including nice) and system code between two
/// samples, in percent.
fn cpu_percent(before: &Ticks, after: &Ticks) -> (f64, f64) {
    let (mut user, mut system, mut total) = (0u64, 0u64, 0u64);
    for (b, a) in before.iter().zip(after) {
        let delta: Vec<u64> = (0..4).map(|i| a[i].saturating_sub(b[i])).collect();
        user += delta[0] + delta[3];
        system += delta[1];
        total += delta.iter().sum::<u64>();
    }
    if total == 0 {
        return (0.0, 0.0);
    }
    (100.0 * user as f64 / total as f64, 100.0 * system as f64 / total as f64)
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

fn report(sample: &Sample) -> String {
    let mut text = format!(
        "Mac  CPU {:.0}% (user {:.0}%, system {:.0}%) of {} cores, load {:.2} {:.2} {:.2}\n",
        sample.user + sample.system,
        sample.user,
        sample.system,
        sample.cores,
        sample.load[0],
        sample.load[1],
        sample.load[2]
    );
    text += &format!(
        "     memory {:.1} of {:.1} GB used ({:.1} GB compressed), swap {:.1} GB\n",
        sample.memory_used as f64 / GB,
        sample.memory_total as f64 / GB,
        sample.memory_compressed as f64 / GB,
        sample.swap_used as f64 / GB
    );
    if let Some(battery) = &sample.battery {
        let state = match (battery.charging, battery.on_ac) {
            (true, _) => "charging",
            (false, true) => "on power",
            (false, false) => "on battery",
        };
        let time = match (battery.minutes, battery.charging, battery.on_ac) {
            (Some(minutes), true, _) => format!(", {}:{:02} to full", minutes / 60, minutes % 60),
            (Some(minutes), false, false) => format!(", {}:{:02} left", minutes / 60, minutes % 60),
            _ => String::new(),
        };
        text += &format!("     battery {}%, {state}{time}\n", battery.percent);
    }
    text += &format!("VM   tpd-linux {:.0}% CPU (of one core)\n", sample.vm_cpu);
    text
}

fn cpu_ticks() -> Option<Ticks> {
    let mut count: libc::natural_t = 0;
    let mut info: libc::processor_info_array_t = std::ptr::null_mut();
    let mut info_count: libc::mach_msg_type_number_t = 0;
    #[allow(deprecated)]
    let host = unsafe { libc::mach_host_self() };
    let result = unsafe {
        libc::host_processor_info(host, libc::PROCESSOR_CPU_LOAD_INFO, &mut count, &mut info, &mut info_count)
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    // CPU_STATE_MAX (4) integers per core: user, system, idle, nice.
    let values = unsafe { std::slice::from_raw_parts(info, info_count as usize) };
    // The counters are unsigned 32-bit values in a signed array.
    let ticks = values
        .as_chunks::<4>()
        .0
        .iter()
        .take(count as usize)
        .map(|core| core.map(|value| value as u32 as u64))
        .collect();
    #[allow(deprecated)]
    unsafe {
        libc::vm_deallocate(
            libc::mach_task_self(),
            info as libc::vm_address_t,
            info_count as usize * size_of::<libc::integer_t>(),
        )
    };
    Some(ticks)
}

/// (used, compressed) in bytes.
fn memory() -> Option<(u64, u64)> {
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = (size_of::<libc::vm_statistics64>() / size_of::<libc::integer_t>()) as libc::mach_msg_type_number_t;
    #[allow(deprecated)]
    let host = unsafe { libc::mach_host_self() };
    let result = unsafe {
        libc::host_statistics64(host, libc::HOST_VM_INFO64, (&raw mut stats).cast(), &mut count)
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    let app = (stats.internal_page_count as u64).saturating_sub(stats.purgeable_count as u64);
    let compressed = stats.compressor_page_count as u64;
    Some(((app + stats.wire_count as u64 + compressed) * page, compressed * page))
}

fn swap_used() -> Option<u64> {
    let mut usage: libc::xsw_usage = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::xsw_usage>();
    let name = CString::new("vm.swapusage").expect("no NUL");
    let result =
        unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut usage).cast(), &mut size, std::ptr::null_mut(), 0) };
    (result == 0).then_some(usage.xsu_used)
}

fn load_average() -> [f64; 3] {
    let mut load = [0.0; 3];
    unsafe { libc::getloadavg(load.as_mut_ptr(), 3) };
    load
}

fn process_cpu_seconds() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

type CFTypeRef = *const c_void;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFTypeRef;
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, source: CFTypeRef) -> CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: CFTypeRef);
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> bool;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;
    fn CFStringCreateWithCString(allocator: CFTypeRef, text: *const c_char, encoding: u32) -> CFTypeRef;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> bool;
}

/// A CFString, released on drop.
struct Key(CFTypeRef);

impl Key {
    fn new(text: &str) -> Key {
        const UTF8: u32 = 0x0800_0100;
        let text = CString::new(text).expect("no NUL");
        Key(unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) })
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

/// The internal battery through IOKit's power sources (IOPowerSources.h); None on a Mac without
/// one.
fn battery() -> Option<Battery> {
    let blob = unsafe { IOPSCopyPowerSourcesInfo() };
    if blob.is_null() {
        return None;
    }
    let list = unsafe { IOPSCopyPowerSourcesList(blob) };
    let found = (!list.is_null())
        .then(|| {
            (0..unsafe { CFArrayGetCount(list) }).find_map(|index| {
                let description = unsafe { IOPSGetPowerSourceDescription(blob, CFArrayGetValueAtIndex(list, index)) };
                (!description.is_null()).then(|| describe(description)).flatten()
            })
        })
        .flatten();
    if !list.is_null() {
        unsafe { CFRelease(list) };
    }
    unsafe { CFRelease(blob) };
    found
}

fn describe(description: CFTypeRef) -> Option<Battery> {
    const SINT32: isize = 3;
    let value = |key: &str| unsafe { CFDictionaryGetValue(description, Key::new(key).0) };
    let number = |key: &str| {
        let value = value(key);
        let mut number = 0i32;
        (!value.is_null() && unsafe { CFNumberGetValue(value, SINT32, (&raw mut number).cast()) }).then_some(number)
    };
    let kind = value("Type");
    if kind.is_null() || !unsafe { CFEqual(kind, Key::new("InternalBattery").0) } {
        return None;
    }
    let current = number("Current Capacity")?;
    let max = number("Max Capacity").filter(|&max| max > 0)?;
    let charging = {
        let value = value("Is Charging");
        !value.is_null() && unsafe { CFBooleanGetValue(value) }
    };
    let on_ac = {
        let value = value("Power Source State");
        !value.is_null() && unsafe { CFEqual(value, Key::new("AC Power").0) }
    };
    let minutes = number(if charging { "Time to Full Charge" } else { "Time to Empty" }).filter(|&m| m >= 0);
    Some(Battery {
        percent: current * 100 / max,
        charging,
        on_ac,
        minutes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_counts_nice_as_user_across_cores() {
        let before = vec![[100, 50, 850, 0], [0, 0, 1000, 0]];
        let after = vec![[200, 100, 900, 50], [100, 0, 1100, 0]];
        // Deltas: core 0 user 100 + nice 50, system 50, idle 50; core 1 user 100, idle 100.
        let (user, system) = cpu_percent(&before, &after);
        assert!((user - 250.0 / 450.0 * 100.0).abs() < 1e-9);
        assert!((system - 50.0 / 450.0 * 100.0).abs() < 1e-9);
        assert_eq!(cpu_percent(&before, &before), (0.0, 0.0));
    }

    #[test]
    fn report_reads_like_activity_monitor() {
        let sample = Sample {
            cores: 14,
            user: 15.4,
            system: 7.6,
            load: [2.31, 1.8, 1.52],
            memory_used: (21.3 * GB) as u64,
            memory_compressed: (2.1 * GB) as u64,
            memory_total: (48.0 * GB) as u64,
            swap_used: 0,
            battery: Some(Battery { percent: 87, charging: true, on_ac: true, minutes: Some(80) }),
            vm_cpu: 18.2,
        };
        assert_eq!(
            report(&sample),
            "Mac  CPU 23% (user 15%, system 8%) of 14 cores, load 2.31 1.80 1.52\n\
             \x20    memory 21.3 of 48.0 GB used (2.1 GB compressed), swap 0.0 GB\n\
             \x20    battery 87%, charging, 1:20 to full\n\
             VM   tpd-linux 18% CPU (of one core)\n"
        );
        let unplugged = Sample {
            battery: Some(Battery { percent: 40, charging: false, on_ac: false, minutes: None }),
            ..sample
        };
        assert!(report(&unplugged).contains("battery 40%, on battery\n"));
    }

    #[test]
    fn the_mac_answers() {
        let ticks = cpu_ticks().expect("host_processor_info");
        assert!(!ticks.is_empty());
        let (used, _) = memory().expect("host_statistics64");
        assert!(used > 0 && used <= crate::host_memory().unwrap());
    }
}
