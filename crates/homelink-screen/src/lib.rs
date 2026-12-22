//! Screen capture, video encoding and decoding, and input injection (Windows).

pub mod capture;
pub mod clipboard;
pub mod convert;
pub mod decoder;
pub mod desktop;
pub mod encoder;
pub mod host;
pub mod input;
pub mod keyhook;
pub mod mf;
pub mod sas;
pub mod selftest;

/// Call once at startup, before any window exists. Without it Windows gives
/// this process scaled-down screen coordinates on displays set above 100%,
/// and mouse positions would land in the wrong place.
pub fn init_process() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    // Fails harmlessly if awareness was already set (for example by the window library).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
