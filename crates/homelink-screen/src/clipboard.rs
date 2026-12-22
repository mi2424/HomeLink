//! Copy on one PC, paste on the other: reading and writing the Windows
//! clipboard's text, and noticing when it changes.

use std::sync::Mutex;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

const CF_UNICODETEXT: u32 = 13;
/// Longer text is not carried across.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

struct Seen {
    /// Windows' change counter at the last look.
    sequence: u32,
    /// The text last carried in either direction, so it is not sent straight back.
    text: String,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// Another program may hold the clipboard for a moment; try a few times.
fn open() -> bool {
    for _ in 0..8 {
        // SAFETY: no window is needed to open the clipboard.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    false
}

fn read() -> Option<String> {
    if !open() {
        return None;
    }
    // SAFETY: the clipboard is open; the memory is locked while it is read and
    // only as many characters as it holds are looked at.
    let text = unsafe {
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|handle| {
            let memory = HGLOBAL(handle.0);
            let pointer = GlobalLock(memory) as *const u16;
            if pointer.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(pointer, GlobalSize(memory) / 2);
            let len = units.iter().position(|c| *c == 0).unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..len]);
            let _ = GlobalUnlock(memory);
            Some(text)
        });
        let _ = CloseClipboard();
        text
    };
    text
}

fn write(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the block is as large as the text; once SetClipboardData
    // succeeds Windows owns it, otherwise it is freed here.
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else { return false };
        let pointer = GlobalLock(memory) as *mut u16;
        if pointer.is_null() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), pointer, wide.len());
        let _ = GlobalUnlock(memory);
        if !open() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        let _ = EmptyClipboard();
        let placed = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))).is_ok();
        let _ = CloseClipboard();
        if !placed {
            let _ = GlobalFree(Some(memory));
        }
        placed
    }
}

/// Puts text that came from the other PC on this PC's clipboard.
pub fn set_text(text: &str) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let placed = write(text);
    // SAFETY: no arguments, no preconditions.
    let sequence = unsafe { GetClipboardSequenceNumber() };
    *seen = Some(Seen { sequence, text: text.to_string() });
    placed
}

/// Text copied on this PC since the last call, if any. Cheap when nothing
/// changed. The first call only takes note of what is there.
pub fn changed_text() -> Option<String> {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: no arguments, no preconditions.
    let sequence = unsafe { GetClipboardSequenceNumber() };
    let Some(state) = seen.as_mut() else {
        *seen = Some(Seen { sequence, text: String::new() });
        return None;
    };
    if state.sequence == sequence {
        return None;
    }
    state.sequence = sequence;
    let text = read()?;
    if text.is_empty() || text.len() > MAX_BYTES || text == state.text {
        return None;
    }
    state.text = text.clone();
    Some(text)
}
