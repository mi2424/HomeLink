//! Makes failures visible. The release build has no console, so without this
//! a startup problem looks like "double-click does nothing".
//!
//! Everything is written to `homelink.log` in the data folder, and a fatal
//! error or crash also opens a message box that names that file.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

const LOG_NAME: &str = "homelink.log";
/// The log starts over once it grows past this size.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// Set while the window is being opened with the first renderer in auto mode.
/// A failure during that time restarts the app with the other renderer
/// instead of reporting an error.
static CAN_SWITCH_RENDERER: AtomicBool = AtomicBool::new(false);

/// Writes each log line to the file and, when there is a console, to it too.
struct Tee(Option<File>);

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(file) = &mut self.0 {
            let _ = file.write_all(buf);
        }
        let _ = std::io::stderr().write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = &mut self.0 {
            let _ = file.flush();
        }
        Ok(())
    }
}

fn open_log(data_dir: &Path, name: &str) -> Option<File> {
    std::fs::create_dir_all(data_dir).ok()?;
    let path = data_dir.join(name);
    let too_big = std::fs::metadata(&path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false);
    let file = OpenOptions::new()
        .create(true)
        .append(!too_big)
        .write(true)
        .truncate(too_big)
        .open(&path)
        .ok()?;
    let _ = LOG_PATH.set(path);
    Some(file)
}

pub fn init(data_dir: &Path, show_dialogs: bool) {
    init_named(data_dir, LOG_NAME, show_dialogs);
}

/// Like `init`, with the log in a file of another name.
pub fn init_named(data_dir: &Path, log_name: &str, show_dialogs: bool) {
    let file = open_log(data_dir, log_name);
    let filter = tracing_subscriber::EnvFilter::try_from_env("HOMELINK_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(Mutex::new(Tee(file)))
        .init();

    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown location".to_string());
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".to_string());
        tracing::error!("crash at {location}: {message}");

        if CAN_SWITCH_RENDERER.swap(false, Ordering::SeqCst) && restart_with_other_renderer() {
            std::process::exit(0);
        }
        fatal(&format!("HomeLink stopped unexpectedly.\n\n{message}\n({location})"), show_dialogs);
        std::process::exit(1);
    }));
}

pub fn allow_renderer_switch(allowed: bool) {
    CAN_SWITCH_RENDERER.store(allowed, Ordering::SeqCst);
}

/// Returns true if a failure right now should restart with the other renderer.
pub fn take_renderer_switch() -> bool {
    CAN_SWITCH_RENDERER.swap(false, Ordering::SeqCst)
}

/// Starts this program again with the same options plus `--renderer wgpu`.
pub fn restart_with_other_renderer() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Drop an earlier "--renderer auto" so the new choice is the only one.
    if let Some(at) = args.iter().position(|a| a == "--renderer") {
        args.drain(at..(at + 2).min(args.len()));
    }
    args.push("--renderer".to_string());
    args.push("wgpu".to_string());
    tracing::warn!("the OpenGL renderer failed; starting again with --renderer wgpu");
    std::process::Command::new(exe).args(args).spawn().is_ok()
}

/// Logs the error and, for the windowed app, shows it in a message box.
/// Tells the user something that is not an error.
pub fn info(message: &str) {
    message_box_with(message, false);
}

pub fn fatal(message: &str, show_dialog: bool) {
    tracing::error!("fatal: {message}");
    eprintln!("HomeLink error: {message}");
    if !show_dialog {
        return;
    }
    let mut text = message.to_string();
    if let Some(path) = LOG_PATH.get() {
        text.push_str(&format!("\n\nDetails were saved to:\n{}", path.display()));
    }
    message_box(&text);
}

fn message_box(text: &str) {
    message_box_with(text, true);
}

#[cfg(windows)]
fn message_box_with(text: &str, error: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    };
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let text = wide(text);
    let title = wide("HomeLink");
    // SAFETY: both pointers are NUL-terminated UTF-16 buffers that outlive the call.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | icon);
    }
}

#[cfg(not(windows))]
fn message_box_with(_text: &str, _error: bool) {}
