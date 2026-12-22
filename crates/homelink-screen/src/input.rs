//! Replays the viewer's mouse and keyboard on this PC, and reports which mouse
//! pointer shape is showing so the viewer can show the same one.

use std::collections::HashSet;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetSystemMetrics, LoadCursorW, CURSORINFO, CURSOR_SHOWING, IDC_APPSTARTING,
    IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// The captured monitor's rectangle on the Windows desktop, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    /// Position inside the shared screen, 0.0 to 1.0 on each axis.
    MouseMove { x: f32, y: f32 },
    /// 0 = left, 1 = right, 2 = middle.
    MouseButton { button: u8, down: bool },
    /// In wheel notches; positive `dy` scrolls up.
    MouseWheel { dx: f32, dy: f32 },
    /// A physical key, by hardware scan code.
    Key { scan: u16, extended: bool, down: bool },
}

/// Injects input and remembers what is held down, so nothing stays pressed on
/// this PC when the viewer disconnects in the middle of a key press.
#[derive(Default)]
pub struct Injector {
    keys: HashSet<(u16, bool)>,
    buttons: HashSet<u8>,
}

fn send(input: INPUT) {
    // SAFETY: one fully initialised INPUT of the declared size.
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    });
}

fn key(scan: u16, extended: bool, down: bool) {
    let mut flags: KEYBD_EVENT_FLAGS = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    });
}

/// Maps a 0..1 position on the shared monitor to the 0..65535 range that
/// Windows uses for absolute mouse positions across all monitors.
pub fn absolute_position(x: f32, y: f32, screen: ScreenRect, virtual_desktop: ScreenRect) -> (i32, i32) {
    let px = screen.left as f32 + x.clamp(0.0, 1.0) * (screen.right - screen.left - 1).max(0) as f32;
    let py = screen.top as f32 + y.clamp(0.0, 1.0) * (screen.bottom - screen.top - 1).max(0) as f32;
    let span_x = (virtual_desktop.right - virtual_desktop.left - 1).max(1) as f32;
    let span_y = (virtual_desktop.bottom - virtual_desktop.top - 1).max(1) as f32;
    (
        ((px - virtual_desktop.left as f32) * 65535.0 / span_x).round() as i32,
        ((py - virtual_desktop.top as f32) * 65535.0 / span_y).round() as i32,
    )
}

fn virtual_desktop() -> ScreenRect {
    // SAFETY: plain metric queries.
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        ScreenRect {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

impl Injector {
    pub fn inject(&mut self, event: InputEvent, screen: ScreenRect) {
        match event {
            InputEvent::MouseMove { x, y } => {
                let (ax, ay) = absolute_position(x, y, screen, virtual_desktop());
                mouse(ax, ay, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
            }
            InputEvent::MouseButton { button, down } => {
                let flags = match (button, down) {
                    (0, true) => MOUSEEVENTF_LEFTDOWN,
                    (0, false) => MOUSEEVENTF_LEFTUP,
                    (1, true) => MOUSEEVENTF_RIGHTDOWN,
                    (1, false) => MOUSEEVENTF_RIGHTUP,
                    (2, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (2, false) => MOUSEEVENTF_MIDDLEUP,
                    _ => return,
                };
                if down {
                    self.buttons.insert(button);
                } else {
                    self.buttons.remove(&button);
                }
                mouse(0, 0, 0, flags);
            }
            InputEvent::MouseWheel { dx, dy } => {
                // One notch is 120 units.
                if dy != 0.0 {
                    mouse(0, 0, (dy * 120.0).round() as i32, MOUSEEVENTF_WHEEL);
                }
                if dx != 0.0 {
                    mouse(0, 0, (dx * 120.0).round() as i32, MOUSEEVENTF_HWHEEL);
                }
            }
            InputEvent::Key { scan, extended, down } => {
                if down {
                    self.keys.insert((scan, extended));
                } else {
                    self.keys.remove(&(scan, extended));
                }
                key(scan, extended, down);
            }
        }
    }

    /// Lets go of every key and button still held.
    pub fn release_all(&mut self) {
        for (scan, extended) in self.keys.drain() {
            key(scan, extended, false);
        }
        for button in self.buttons.drain().collect::<Vec<_>>() {
            let flags = match button {
                0 => MOUSEEVENTF_LEFTUP,
                1 => MOUSEEVENTF_RIGHTUP,
                _ => MOUSEEVENTF_MIDDLEUP,
            };
            mouse(0, 0, 0, flags);
        }
    }
}

/// Injects input from a thread of its own. Input only reaches the desktop the
/// sending thread is attached to, so this thread keeps following the one that
/// is showing (see `desktop`). Dropping it releases everything still held.
pub struct InputThread {
    events: std::sync::mpsc::Sender<(InputEvent, ScreenRect)>,
}

impl InputThread {
    pub fn start() -> Self {
        let (events, incoming) = std::sync::mpsc::channel::<(InputEvent, ScreenRect)>();
        std::thread::Builder::new()
            .name("screen-input".into())
            .spawn(move || {
                let mut injector = Injector::default();
                let mut showing = crate::desktop::follow();
                let mut checked = std::time::Instant::now();
                while let Ok((event, screen)) = incoming.recv() {
                    if checked.elapsed() > std::time::Duration::from_millis(200) {
                        checked = std::time::Instant::now();
                        let now = crate::desktop::showing();
                        if now.is_some() && now != showing {
                            // Keys held on the old desktop would stay down there.
                            injector.release_all();
                            showing = crate::desktop::follow();
                        }
                    }
                    injector.inject(event, screen);
                }
            })
            .expect("cannot start the input thread");
        Self { events }
    }

    pub fn send(&self, event: InputEvent, screen: ScreenRect) {
        let _ = self.events.send((event, screen));
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// The name of the standard pointer currently showing ("arrow", "ibeam", ...),
/// "hidden" when there is none, or "arrow" for an application's own pointer.
pub fn cursor_kind() -> &'static str {
    // SAFETY: CURSORINFO is initialised with its size as the API requires.
    unsafe {
        let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut info).is_err() {
            return "arrow";
        }
        if info.flags.0 & CURSOR_SHOWING.0 == 0 {
            return "hidden";
        }
        let standard = [
            (IDC_ARROW, "arrow"),
            (IDC_IBEAM, "ibeam"),
            (IDC_HAND, "hand"),
            (IDC_SIZEWE, "size_we"),
            (IDC_SIZENS, "size_ns"),
            (IDC_SIZENWSE, "size_nwse"),
            (IDC_SIZENESW, "size_nesw"),
            (IDC_SIZEALL, "move"),
            (IDC_WAIT, "wait"),
            (IDC_APPSTARTING, "progress"),
            (IDC_CROSS, "cross"),
            (IDC_NO, "no"),
            (IDC_HELP, "help"),
        ];
        for (id, name) in standard {
            if LoadCursorW(None, id).is_ok_and(|shared| shared == info.hCursor) {
                return name;
            }
        }
        "arrow"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_positions_onto_the_whole_desktop() {
        let single = ScreenRect { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert_eq!(absolute_position(0.0, 0.0, single, single), (0, 0));
        assert_eq!(absolute_position(1.0, 1.0, single, single), (65535, 65535));
        assert_eq!(absolute_position(5.0, -1.0, single, single), (65535, 0));

        // Shared monitor on the right of another one: its left edge is the
        // middle of the desktop.
        let right = ScreenRect { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let both = ScreenRect { left: 0, top: 0, right: 3840, bottom: 1080 };
        let (x, _) = absolute_position(0.0, 0.0, right, both);
        assert!((x - 32776).abs() <= 1, "{x}");

        // A monitor to the left has negative coordinates.
        let left = ScreenRect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let spans = ScreenRect { left: -1920, top: 0, right: 1920, bottom: 1080 };
        assert_eq!(absolute_position(0.0, 0.0, left, spans), (0, 0));
    }
}
