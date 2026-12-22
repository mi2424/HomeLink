//! Development check of input injection that does not disturb the person at
//! the PC: the mouse is "moved" to the exact place it already is, and the key
//! pressed is F13, which no ordinary keyboard has.
//!     cargo run --release -p homelink-screen --example input_check

use homelink_screen::capture::Capturer;
use homelink_screen::input::{InputEvent, Injector, ScreenRect};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F13};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).unwrap() };
    p
}

fn main() -> anyhow::Result<()> {
    homelink_screen::init_process();
    let capturer = Capturer::new()?;
    let d = capturer.desktop;
    let screen = ScreenRect { left: d.left, top: d.top, right: d.right, bottom: d.bottom };
    println!("shared screen: {screen:?}, pointer shape: {}", homelink_screen::input::cursor_kind());
    let mut injector = Injector::default();

    let before = cursor();
    let inside = before.x >= d.left && before.x < d.right && before.y >= d.top && before.y < d.bottom;
    if inside {
        let x = (before.x - d.left) as f32 / (d.right - d.left - 1) as f32;
        let y = (before.y - d.top) as f32 / (d.bottom - d.top - 1) as f32;
        injector.inject(InputEvent::MouseMove { x, y }, screen);
        std::thread::sleep(std::time::Duration::from_millis(30));
        let after = cursor();
        println!("mouse: was ({}, {}), after injecting the same place ({}, {})", before.x, before.y, after.x, after.y);
        anyhow::ensure!((after.x - before.x).abs() <= 1 && (after.y - before.y).abs() <= 1, "the mouse landed in the wrong place");
    } else {
        println!("mouse: pointer is on another monitor, position check skipped");
    }

    // F13: scan code 0x64.
    injector.inject(InputEvent::Key { scan: 0x64, extended: false, down: true }, screen);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let down = unsafe { GetAsyncKeyState(VK_F13.0 as i32) } as u16 & 0x8000 != 0;
    // Dropping the injector must release the key by itself.
    drop(injector);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let still = unsafe { GetAsyncKeyState(VK_F13.0 as i32) } as u16 & 0x8000 != 0;
    println!("keyboard: F13 held after key-down: {down}; held after the injector was dropped: {still}");
    anyhow::ensure!(down && !still, "key injection or release did not work");
    println!("ok");
    Ok(())
}
