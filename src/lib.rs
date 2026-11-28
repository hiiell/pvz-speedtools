//! External speed modifier for Plants vs. Zombies: GOTY (32-bit).
//!
//! The game (PopCap SexyAppFramework) measures time through the Windows timer
//! APIs.  Hooking `QueryPerformanceCounter`, `timeGetTime` and `GetTickCount`
//! and returning a *virtual* clock makes the whole game simulate faster
//! without touching any game code.
//!
//! Every clock uses the same rule:
//!
//! `virtual = base_virtual + (real - base_real) * speed`
//!
//! When the speed changes we move the base point to "now", computing the new
//! base from the old speed.  The virtual clock is therefore continuous: no
//! time jump, no freeze and no crash when a hotkey is pressed.

use std::ffi::c_void;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use retour::RawDetour;
use windows::core::{BOOL, PCSTR};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HMODULE, TRUE};
use windows::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleHandleA, GetProcAddress, LoadLibraryA,
};
use windows::Win32::System::Threading::{CreateThread, THREAD_CREATION_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

// x86 `extern "system"` is stdcall, which is the calling convention of the
// WINAPI functions we detour.
type QueryPerformanceCounterFn = unsafe extern "system" fn(*mut i64) -> i32;
type TimeGetTimeFn = unsafe extern "system" fn() -> u32;
type GetTickCountFn = unsafe extern "system" fn() -> u32;

const DLL_PROCESS_DETACH: u32 = 0;
const DLL_PROCESS_ATTACH: u32 = 1;

const VK_END: i32 = 0x23;
const VK_F1: i32 = 0x70;
const VK_F2: i32 = 0x71;
const VK_F3: i32 = 0x72;

/// Bit representation of the current speed multiplier (`f32`), default 1.0.
static SPEED_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
/// Whether the detours are currently routing calls to our hooks.
static HOOKS_ENABLED: AtomicBool = AtomicBool::new(false);
/// Tells the background thread to stop (also used on `DLL_PROCESS_DETACH`).
static WORKER_RUNNING: AtomicBool = AtomicBool::new(true);

// Trampolines point at the original, unhooked functions.  `OnceLock` keeps
// them lock-free for the hot path and they stay valid while `HOOKS` is alive.
static QPC_ORIGINAL: OnceLock<QueryPerformanceCounterFn> = OnceLock::new();
static TIME_GET_TIME_ORIGINAL: OnceLock<TimeGetTimeFn> = OnceLock::new();
static GET_TICK_COUNT_ORIGINAL: OnceLock<GetTickCountFn> = OnceLock::new();

/// One anchor point for a virtual clock.  The real timestamp is stored as
/// `u64` so the 32-bit millisecond timers wrap correctly via `wrapping_sub`.
#[derive(Clone, Copy)]
struct SyncPoint {
    base_real: u64,
    base_virtual: f64,
}

impl SyncPoint {
    const fn new() -> Self {
        Self {
            base_real: 0,
            base_virtual: 0.0,
        }
    }

    fn virtual_time(&self, real: u64, speed: f64) -> f64 {
        let elapsed = real.wrapping_sub(self.base_real) as f64;
        self.base_virtual + elapsed * speed
    }

    /// Move the anchor to `real`, preserving the virtual time at that moment.
    fn rebase(&mut self, real: u64, speed: f64) {
        self.base_virtual = self.virtual_time(real, speed);
        self.base_real = real;
    }
}

struct Clock {
    qpc: SyncPoint,
    time_get_time: SyncPoint,
    tick_count: SyncPoint,
}

impl Clock {
    const fn new() -> Self {
        Self {
            qpc: SyncPoint::new(),
            time_get_time: SyncPoint::new(),
            tick_count: SyncPoint::new(),
        }
    }
}

static CLOCK: Mutex<Clock> = Mutex::new(Clock::new());

struct Hooks {
    qpc: RawDetour,
    time_get_time: RawDetour,
    tick_count: RawDetour,
}

static HOOKS: Mutex<Option<Hooks>> = Mutex::new(None);

fn lock_clock() -> MutexGuard<'static, Clock> {
    // A poisoned mutex must not crash the game: recover its data instead.
    CLOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[inline]
fn current_speed() -> f32 {
    f32::from_bits(SPEED_BITS.load(Ordering::Acquire))
}

/// Reads the untouched (trampoline) value of each real clock.
fn real_clocks() -> (Option<u64>, Option<u64>, Option<u64>) {
    let qpc = QPC_ORIGINAL.get().and_then(|original| {
        let mut value = 0_i64;
        if unsafe { original(&mut value) } != 0 {
            Some(value as u64)
        } else {
            None
        }
    });
    let time_get_time = TIME_GET_TIME_ORIGINAL
        .get()
        .map(|original| unsafe { original() } as u64);
    let tick_count = GET_TICK_COUNT_ORIGINAL
        .get()
        .map(|original| unsafe { original() } as u64);
    (qpc, time_get_time, tick_count)
}

/// Changes the multiplier smoothly: all clocks are rebased at their current
/// virtual time before the new speed becomes visible to the hooks.
fn apply_speed(multiplier: f32) {
    if !multiplier.is_finite() || multiplier < 0.0 {
        return;
    }

    // Read real time before taking the lock: this avoids calling a (possibly
    // re-entered) Windows API while holding it.  The tiny race window only
    // causes sub-millisecond skew, never a time jump.
    let (qpc_real, time_real, tick_real) = real_clocks();

    let mut clock = lock_clock();
    let old_speed = current_speed() as f64;
    if let Some(real) = qpc_real {
        clock.qpc.rebase(real, old_speed);
    }
    if let Some(real) = time_real {
        clock.time_get_time.rebase(real, old_speed);
    }
    if let Some(real) = tick_real {
        clock.tick_count.rebase(real, old_speed);
    }
    SPEED_BITS.store(multiplier.to_bits(), Ordering::Release);
}

/// Exported for external tools that want to change the speed directly.
#[no_mangle]
pub extern "C" fn pvz_speedhack_set_speed(multiplier: f32) {
    apply_speed(multiplier);
}

/// Exported for external tools that want to read the current multiplier.
#[no_mangle]
pub extern "C" fn pvz_speedhack_get_speed() -> f32 {
    current_speed()
}

unsafe extern "system" fn hooked_query_performance_counter(value: *mut i64) -> i32 {
    let Some(original) = QPC_ORIGINAL.get() else {
        return 0;
    };

    let mut real = 0_i64;
    if original(&mut real) == 0 {
        return 0;
    }

    if !HOOKS_ENABLED.load(Ordering::Acquire) {
        if !value.is_null() {
            *value = real;
        }
        return 1;
    }

    let speed = current_speed() as f64;
    let virtual_value = lock_clock().qpc.virtual_time(real as u64, speed);
    if !value.is_null() {
        *value = virtual_value.round() as i64;
    }
    1
}

unsafe extern "system" fn hooked_time_get_time() -> u32 {
    let Some(original) = TIME_GET_TIME_ORIGINAL.get() else {
        return 0;
    };
    let real = original() as u64;
    if !HOOKS_ENABLED.load(Ordering::Acquire) {
        return real as u32;
    }

    let speed = current_speed() as f64;
    let virtual_value = lock_clock().time_get_time.virtual_time(real, speed);
    virtual_value.round() as u64 as u32
}

unsafe extern "system" fn hooked_get_tick_count() -> u32 {
    let Some(original) = GET_TICK_COUNT_ORIGINAL.get() else {
        return 0;
    };
    let real = original() as u64;
    if !HOOKS_ENABLED.load(Ordering::Acquire) {
        return real as u32;
    }

    let speed = current_speed() as f64;
    let virtual_value = lock_clock().tick_count.virtual_time(real, speed);
    virtual_value.round() as u64 as u32
}

unsafe fn proc_address(module: HMODULE, name: &[u8]) -> Option<*const ()> {
    // `name` must be NUL-terminated (all callers use byte-string literals).
    let address = GetProcAddress(module, PCSTR(name.as_ptr()))?;
    Some(address as *const ())
}

/// Creates and enables all three detours.  A failure rolls back the ones
/// already enabled so the game is never left with a half-installed hook.
fn install_hooks() -> bool {
    unsafe {
        let Ok(kernel32) = GetModuleHandleA(PCSTR(b"kernel32.dll\0".as_ptr())) else {
            return false;
        };
        // PvZ does not necessarily load winmm at startup.
        let Ok(winmm) = LoadLibraryA(PCSTR(b"winmm.dll\0".as_ptr())) else {
            return false;
        };

        let Some(qpc_addr) = proc_address(kernel32, b"QueryPerformanceCounter\0") else {
            return false;
        };
        let Some(tick_addr) = proc_address(kernel32, b"GetTickCount\0") else {
            return false;
        };
        let Some(time_addr) = proc_address(winmm, b"timeGetTime\0") else {
            return false;
        };

        let Ok(qpc) = RawDetour::new(qpc_addr, hooked_query_performance_counter as *const ())
        else {
            return false;
        };
        let Ok(time_get_time) = RawDetour::new(time_addr, hooked_time_get_time as *const ()) else {
            return false;
        };
        let Ok(tick_count) = RawDetour::new(tick_addr, hooked_get_tick_count as *const ()) else {
            return false;
        };

        let _ = QPC_ORIGINAL.set(mem::transmute::<*const (), QueryPerformanceCounterFn>(
            qpc.trampoline() as *const (),
        ));
        let _ = TIME_GET_TIME_ORIGINAL.set(mem::transmute::<*const (), TimeGetTimeFn>(
            time_get_time.trampoline() as *const (),
        ));
        let _ = GET_TICK_COUNT_ORIGINAL.set(mem::transmute::<*const (), GetTickCountFn>(
            tick_count.trampoline() as *const (),
        ));

        if qpc.enable().is_err() {
            return false;
        }
        if time_get_time.enable().is_err() {
            let _ = qpc.disable();
            return false;
        }
        if tick_count.enable().is_err() {
            let _ = qpc.disable();
            let _ = time_get_time.disable();
            return false;
        }

        let mut hooks = HOOKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *hooks = Some(Hooks {
            qpc,
            time_get_time,
            tick_count,
        });
        HOOKS_ENABLED.store(true, Ordering::Release);
        true
    }
}

/// Disables the detours.  Safe to call more than once.
fn uninstall_hooks() {
    HOOKS_ENABLED.store(false, Ordering::Release);
    let hooks = HOOKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(hooks) = hooks.as_ref() {
        unsafe {
            let _ = hooks.qpc.disable();
            let _ = hooks.time_get_time.disable();
            let _ = hooks.tick_count.disable();
        }
    }
}

fn key_down(virtual_key: i32) -> bool {
    // The high bit is set while the key is down.
    unsafe { (GetAsyncKeyState(virtual_key) as u16 & 0x8000) != 0 }
}

fn worker() {
    if !install_hooks() {
        return;
    }

    // Edge detection: a held key changes the speed only once.
    let keys = [VK_F1, VK_F2, VK_F3, VK_END];
    let mut previous = 0_u8;

    while WORKER_RUNNING.load(Ordering::Acquire) {
        let mut current = 0_u8;
        for (index, key) in keys.iter().enumerate() {
            if key_down(*key) {
                current |= 1 << index;
            }
        }
        let pressed = current & !previous;
        previous = current;

        if pressed & (1 << 0) != 0 {
            apply_speed(1.0);
        } else if pressed & (1 << 1) != 0 {
            apply_speed(2.0);
        } else if pressed & (1 << 2) != 0 {
            apply_speed(3.0);
        } else if pressed & (1 << 3) != 0 {
            uninstall_hooks();
            WORKER_RUNNING.store(false, Ordering::Release);
            break;
        }

        std::thread::sleep(Duration::from_millis(30));
    }
}

extern "system" fn worker_thread(_parameter: *mut c_void) -> u32 {
    worker();
    0
}

/// DLL entry point.  Only lightweight work is done under the loader lock;
/// hooking and hotkey polling happen in a dedicated thread.
#[no_mangle]
pub extern "system" fn DllMain(instance: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    match reason {
        DLL_PROCESS_ATTACH => {
            unsafe {
                let _ = DisableThreadLibraryCalls(HMODULE(instance.0));
                if let Ok(thread) = CreateThread(
                    None,
                    0,
                    Some(worker_thread),
                    Some(instance.0),
                    THREAD_CREATION_FLAGS(0),
                    None,
                ) {
                    let _ = CloseHandle(thread);
                }
            }
            TRUE
        }
        DLL_PROCESS_DETACH => {
            WORKER_RUNNING.store(false, Ordering::Release);
            uninstall_hooks();
            TRUE
        }
        _ => TRUE,
    }
}
