//! Display brightness, written the way Windows' own slider writes it.
//!
//! The slider has to follow the pointer, and that only works if one write costs microseconds. Two fast paths are tried
//! before WMI, which spends 100 ms and more per call (WMI wakes the whole CIM stack): the video driver's own IOCTL on
//! `\\.\LCD`, and DDC/CI through dxva2's `SetMonitorBrightness` — the call the Settings app makes. WMI stays as the last
//! resort, and there it is applied to the settled value only, because queueing one slow call per pixel turns a drag into a
//! slideshow of a few steps.
//!
//! The device handles are opened once: a `CreateFileW` on `\\.\LCD` per frame was the second half of the stutter.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Graphics::Gdi::HMONITOR;
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::IO::DeviceIoControl;

pub const BRIGHT_UNKNOWN: i32 = -1;

static WANT: AtomicI32 = AtomicI32::new(-1); // the newest value a slider asked for, -1 = nothing pending
static STARTED: AtomicBool = AtomicBool::new(false);
static LCD: AtomicIsize = AtomicIsize::new(0); // handle on \\.\LCD: 0 = not opened yet, -1 = this machine has none
static MON: AtomicIsize = AtomicIsize::new(0); // a physical monitor's handle from dxva2, same encoding

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The built-in panel through the video driver (`\\.\LCD`, what Windows' slider talks to): no admin rights, no PowerShell.
/// IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS 0x230498 answers (policy, AC %, DC %); IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS 0x23049C
/// takes the same three bytes (policy 3: both). No panel (a desktop PC) = the open fails.
unsafe fn lcd_io(code: u32, input: Option<[u8; 3]>) -> Option<[u8; 3]> {
    unsafe {
        let mut h = LCD.load(Relaxed);
        if h == 0 {
            let n = CreateFileW(wide(r"\\.\LCD").as_ptr(), 0xC000_0000, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
            h = if n == INVALID_HANDLE_VALUE { -1 } else { n as isize };
            LCD.store(h, Relaxed);
        }
        if h == -1 {
            return None;
        }
        let (mut out, mut n) = ([0u8; 3], 0u32);
        let ok = match input {
            Some(i) => DeviceIoControl(h as HANDLE, code, i.as_ptr().cast(), 3, std::ptr::null_mut(), 0, &mut n, std::ptr::null_mut()),
            None => DeviceIoControl(h as HANDLE, code, std::ptr::null(), 0, out.as_mut_ptr().cast(), 3, &mut n, std::ptr::null_mut()),
        } != 0;
        if !ok && input.is_none() {
            LCD.store(0, Relaxed); // the device went away (a monitor was unplugged): look again next time
        }
        ok.then_some(out)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PhysicalMonitor {
    h: HANDLE,
    desc: [u16; 128],
}

type FnNum = unsafe extern "system" fn(HMONITOR, *mut u32) -> i32;
type FnGet = unsafe extern "system" fn(HMONITOR, u32, *mut PhysicalMonitor) -> i32;
type FnSet = unsafe extern "system" fn(HANDLE, u32) -> i32;

static DXVA: AtomicIsize = AtomicIsize::new(0); // the dxva2 module, or -1

/// DDC/CI through dxva2: `SetMonitorBrightness` on the primary display's physical monitor. Loaded by hand so the build
/// needs no import library; the handle is kept open for the life of the process.
unsafe fn dxva2(v: i32) -> bool {
    use windows_sys::Win32::Graphics::Gdi::MonitorFromPoint;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let mut m = MON.load(Relaxed);
        if m == -1 {
            return false;
        }
        let mut lib = DXVA.load(Relaxed);
        if lib == 0 {
            lib = LoadLibraryW(wide("dxva2.dll").as_ptr()) as isize;
            DXVA.store(if lib == 0 { -1 } else { lib }, Relaxed);
        }
        if lib == -1 {
            return false;
        }
        if m == 0 {
            let num: Option<FnNum> = GetProcAddress(lib as _, b"GetNumberOfPhysicalMonitorsFromHMONITOR\0".as_ptr()).map(|f| std::mem::transmute(f));
            let get: Option<FnGet> = GetProcAddress(lib as _, b"GetPhysicalMonitorsFromHMONITOR\0".as_ptr()).map(|f| std::mem::transmute(f));
            let (Some(num), Some(get)) = (num, get) else {
                MON.store(-1, Relaxed);
                return false;
            };
            let pt = windows_sys::Win32::Foundation::POINT { x: 1, y: 1 };
            let hmon = MonitorFromPoint(pt, 1); // MONITOR_DEFAULTTOPRIMARY
            let mut n = 0u32;
            if hmon.is_null() || num(hmon, &mut n) == 0 || n == 0 {
                MON.store(-1, Relaxed);
                return false;
            }
            let mut arr = vec![PhysicalMonitor { h: std::ptr::null_mut(), desc: [0; 128] }; n as usize];
            if get(hmon, n, arr.as_mut_ptr()) == 0 {
                MON.store(-1, Relaxed);
                return false;
            }
            m = arr[0].h as isize;
            MON.store(m, Relaxed);
            std::mem::forget(arr); // the handles live as long as we do (closed by the system at exit)
        }
        let set: Option<FnSet> = GetProcAddress(lib as _, b"SetMonitorBrightness\0".as_ptr()).map(|f| std::mem::transmute(f));
        let Some(set) = set else {
            MON.store(-1, Relaxed);
            return false;
        };
        if set(m as HANDLE, v.clamp(0, 100) as u32) != 0 {
            return true;
        }
        MON.store(0, Relaxed); // the monitor handle died (or the panel refuses DDC/CI): try to take it again next time
        false
    }
}

/// Writes `v` the fast way. false = neither fast path answered (callers fall back to WMI, but only when it is worth it).
pub fn apply(v: i32) -> bool {
    let v = v.clamp(0, 100);
    unsafe {
        let b = v as u8;
        if lcd_io(0x23_049C, Some([3, b, b])).is_some() {
            return true;
        }
        dxva2(v)
    }
}

/// The current level, 0..100. `-1` = this display cannot be dimmed (a desktop monitor on a fixed backlight).
pub fn read() -> i32 {
    unsafe {
        let ac = {
            let mut s: windows_sys::Win32::System::Power::SYSTEM_POWER_STATUS = std::mem::zeroed();
            windows_sys::Win32::System::Power::GetSystemPowerStatus(&mut s) != 0 && s.ACLineStatus == 1
        };
        if let Some(b) = lcd_io(0x23_0498, None).map(|b| if ac { b[1] } else { b[2] } as i32).filter(|v| (0..=100).contains(v)) {
            return b;
        }
        crate::wmi::int(r"root\WMI", "SELECT CurrentBrightness FROM WmiMonitorBrightness", "CurrentBrightness").unwrap_or(BRIGHT_UNKNOWN)
    }
}

/// Asks for `v`; the worker below writes it. A drag calls this for every pixel it moves, and each call simply replaces
/// the value the worker has not picked up yet — so the display always ends on the value under the pointer, never on one
/// that a slow write overtook.
pub fn request(v: i32) {
    WANT.store(v.clamp(0, 100), Relaxed);
    if STARTED.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(|| loop {
        let v = WANT.swap(-1, Relaxed);
        if v < 0 {
            std::thread::sleep(std::time::Duration::from_millis(8));
            continue;
        }
        let done = apply(v);
        // WMI spends 100 ms and more: never queue it behind a moving pointer, only take the value the drag settled on
        if !done && WANT.load(Relaxed) < 0 {
            crate::wmi::set_brightness(v as u8);
        }
    });
}
