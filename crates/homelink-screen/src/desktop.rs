//! Windows keeps the sign-in screen, the lock screen and "Do you want to
//! allow this app..." prompts on a desktop of their own, separate from the
//! one with the user's windows. A thread can only capture, and send input to,
//! the desktop it is attached to. This module moves a thread to whichever
//! desktop is showing right now.
//!
//! Reaching the secure desktops needs the SYSTEM account, which is how the
//! HomeLink service runs its agent. In an ordinary user's process the calls
//! simply fail for those desktops and the thread stays where it was.

use std::cell::Cell;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};

/// Everything needed to look at a desktop and type into it.
const ACCESS: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x01FF);

thread_local! {
    /// The desktop this thread was last moved to, kept open while in use.
    static ATTACHED: Cell<isize> = const { Cell::new(0) };
}

fn name_of(desktop: HDESK) -> Option<String> {
    let mut buffer = [0u16; 128];
    let mut needed = 0u32;
    // SAFETY: the buffer and its size in bytes are passed together.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(buffer.as_mut_ptr() as *mut _),
            (buffer.len() * 2) as u32,
            Some(&mut needed),
        )
        .ok()?;
    }
    let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// The name of the desktop that is showing now ("Default" for the normal
/// one, "Winlogon" for sign-in, lock and permission prompts). `None` when
/// this process is not allowed to open it.
pub fn showing() -> Option<String> {
    // SAFETY: the handle is closed before returning.
    unsafe {
        let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, ACCESS).ok()?;
        let name = name_of(desktop);
        let _ = CloseDesktop(desktop);
        name
    }
}

/// Moves the calling thread to the desktop that is showing now and returns
/// its name. The thread must own no windows. `None` means it could not be
/// done and the thread is where it was.
pub fn follow() -> Option<String> {
    // SAFETY: the new handle replaces the previous one, which is closed only
    // after the thread has left it.
    unsafe {
        let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, ACCESS).ok()?;
        let name = name_of(desktop);
        if SetThreadDesktop(desktop).is_err() {
            let _ = CloseDesktop(desktop);
            return None;
        }
        let previous = ATTACHED.with(|a| a.replace(desktop.0 as isize));
        if previous != 0 {
            let _ = CloseDesktop(HDESK(previous as *mut _));
        }
        name
    }
}
