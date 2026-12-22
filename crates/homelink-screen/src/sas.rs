//! Ctrl+Alt+Del. Windows accepts this key combination only from the real
//! keyboard, or from a service that asks for it officially. The HomeLink
//! service waits on a named signal; raising it here asks the service to do so.

use windows::core::w;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};

/// The signal's name, shared with the service (see the app's `service` module).
pub const EVENT_NAME: &str = "Global\\HomeLinkSecureAttention";

/// Asks for Ctrl+Alt+Del. False when HomeLink is not installed as a service
/// on this PC, in which case nothing happens.
pub fn request() -> bool {
    // SAFETY: the handle is closed before returning.
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, w!("Global\\HomeLinkSecureAttention")) else {
            return false;
        };
        let raised = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        raised
    }
}
