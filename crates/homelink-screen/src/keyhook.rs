//! Captures the keyboard on the viewing PC while a remote screen has the
//! focus, so every key, including the Windows key and Alt+Tab, goes to the
//! other PC instead of acting here. (Ctrl+Alt+Del cannot be captured; Windows
//! always keeps that one.)
//!
//! The hook exists only while capturing. A keyboard hook makes all typing on
//! this PC wait for the thread that installed it, so it must not stay
//! installed while idle.

use std::collections::HashSet;
use std::sync::Mutex;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    LLKHF_INJECTED, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

use crate::input::InputEvent;

type Sink = Box<dyn Fn(InputEvent) + Send>;

struct Capture {
    hook: isize,
    sink: Sink,
    /// Keys the other PC believes are held down.
    held: HashSet<(u16, bool)>,
}

static CAPTURE: Mutex<Option<Capture>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Capture>> {
    CAPTURE.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == 0 {
        // SAFETY: for a low-level keyboard hook with code 0, lparam points at
        // a KBDLLHOOKSTRUCT valid for the duration of the call.
        let key = unsafe { *(lparam.0 as *const KBDLLHOOKSTRUCT) };
        // Injected keys are skipped: they are not the user typing, and when
        // both ends run on one PC they are our own output coming back.
        let injected = key.flags.0 & LLKHF_INJECTED.0 != 0;
        let scan = key.scanCode as u16;
        if !injected && scan != 0 && key.scanCode <= 0xff {
            if let Some(capture) = lock().as_mut() {
                let extended = key.flags.0 & LLKHF_EXTENDED.0 != 0;
                let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
                if down {
                    capture.held.insert((scan, extended));
                } else {
                    capture.held.remove(&(scan, extended));
                }
                (capture.sink)(InputEvent::Key { scan, extended, down });
                // Handled: the key does nothing on this PC.
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Starts sending every key press to `sink`. Call from the thread that runs
/// the window's message loop. Returns false if Windows refused the hook.
pub fn start(sink: Sink) -> bool {
    stop();
    // SAFETY: `on_key` matches the hook signature and stays valid for the
    // life of the program.
    let hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0) } {
        Ok(hook) => hook,
        Err(e) => {
            tracing::warn!("cannot capture the keyboard: {e}");
            return false;
        }
    };
    *lock() = Some(Capture { hook: hook.0 as isize, sink, held: HashSet::new() });
    true
}

/// Stops capturing and lets go of any key still held on the other PC.
pub fn stop() {
    let Some(capture) = lock().take() else { return };
    // SAFETY: the handle came from SetWindowsHookExW and is removed once.
    unsafe {
        let _ = UnhookWindowsHookEx(HHOOK(capture.hook as *mut _));
    }
    for (scan, extended) in capture.held {
        (capture.sink)(InputEvent::Key { scan, extended, down: false });
    }
}

pub fn is_active() -> bool {
    lock().is_some()
}
