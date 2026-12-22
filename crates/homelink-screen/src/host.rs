//! The sharing side: a thread that captures this PC's screen, encodes it, and
//! hands the video to whoever sends it over the network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use tokio::sync::mpsc;

use crate::capture::{Captured, Capturer};
use crate::desktop;
use crate::convert::{bgra_to_nv12, nv12_len};
use crate::encoder::{EncodedFrame, Encoder, EncoderConfig};
use crate::input::{cursor_kind, ScreenRect};

const FPS: u32 = 60;
/// Frames allowed to wait for the network. When it is full, capturing pauses,
/// so a slow connection lowers the frame rate instead of adding delay.
const QUEUE: usize = 3;

pub enum HostEvent {
    /// Sent before the first frame, and again if the resolution changes.
    Started { width: u32, height: u32, fps: u32, encoder: String, monitors: u32, monitor: u32 },
    /// Text was copied on this PC.
    Clipboard(String),
    Frame(EncodedFrame),
    Cursor(&'static str),
    /// The screen cannot be shared right now (for example a locked PC). The
    /// host keeps trying.
    Unavailable(String),
}

/// What the viewer can choose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Choices {
    /// 0 = the primary monitor.
    pub monitor: u32,
    /// 0 = light, 1 = normal, 2 = sharpest.
    pub quality: u8,
}

impl Default for Choices {
    fn default() -> Self {
        Self { monitor: 0, quality: 1 }
    }
}

pub struct Host {
    pub events: mpsc::Receiver<HostEvent>,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    screen: Arc<Mutex<ScreenRect>>,
    choices: Arc<Mutex<Choices>>,
}

/// The parts of a running host that other tasks need while the video events
/// are being read elsewhere.
#[derive(Clone)]
pub struct HostControl {
    keyframe: Arc<AtomicBool>,
    screen: Arc<Mutex<ScreenRect>>,
    choices: Arc<Mutex<Choices>>,
}

impl HostControl {
    /// Asks for a frame that can be decoded on its own.
    pub fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }

    /// Switches to another monitor. Sharing restarts within a moment.
    pub fn select_monitor(&self, monitor: u32) {
        self.choices.lock().unwrap_or_else(|e| e.into_inner()).monitor = monitor.min(15);
    }

    pub fn set_quality(&self, quality: u8) {
        self.choices.lock().unwrap_or_else(|e| e.into_inner()).quality = quality.min(2);
    }

    /// Where the shared monitor is on the desktop, for placing the mouse.
    pub fn screen(&self) -> ScreenRect {
        *self.screen.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Host {
    pub fn control(&self) -> HostControl {
        HostControl { keyframe: self.keyframe.clone(), screen: self.screen.clone(), choices: self.choices.clone() }
    }

    pub fn start() -> Self {
        let (tx, events) = mpsc::channel(QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(false));
        let screen = Arc::new(Mutex::new(ScreenRect::default()));
        let choices = Arc::new(Mutex::new(Choices::default()));
        let shared = (stop.clone(), keyframe.clone(), screen.clone(), choices.clone());
        std::thread::Builder::new()
            .name("screen-host".into())
            .spawn(move || run(tx, shared.0, shared.1, shared.2, shared.3))
            .expect("cannot start the screen sharing thread");
        Self { events, stop, keyframe, screen, choices }
    }

}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run(
    tx: mpsc::Sender<HostEvent>,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    screen: Arc<Mutex<ScreenRect>>,
    choices: Arc<Mutex<Choices>>,
) {
    // Windows sleeps in 15 ms steps by default; 1 ms keeps the frame pacing even.
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
    }
    let mut reported = String::new();
    while !stop.load(Ordering::Relaxed) && !tx.is_closed() {
        match share(&tx, &stop, &keyframe, &screen, &choices) {
            Ok(Ended::Stopped) => break,
            // The viewer chose another monitor or quality: start again at once.
            Ok(Ended::NewChoices) => reported.clear(),
            Err(e) => {
                // Typical causes: the lock screen, a UAC prompt, a resolution
                // change. Capture is set up again from scratch.
                let reason = format!("{e:#}");
                tracing::warn!("screen sharing interrupted: {reason}");
                if reason != reported {
                    let _ = tx.blocking_send(HostEvent::Unavailable(reason.clone()));
                    reported = reason;
                }
                std::thread::sleep(Duration::from_millis(700));
            }
        }
    }
    unsafe {
        windows::Win32::Media::timeEndPeriod(1);
    }
}

enum Ended {
    Stopped,
    NewChoices,
}

/// Attaches this thread to the desktop that is showing and starts capturing it.
fn open_capture(monitor: u32) -> Result<(Capturer, Option<String>)> {
    let showing = desktop::follow();
    Ok((Capturer::open(monitor as usize)?, showing))
}

/// The same, patiently: while Windows switches desktops capture is refused
/// for a moment.
fn reopen_capture(stop: &AtomicBool, monitor: u32) -> Result<(Capturer, Option<String>)> {
    let mut last = None;
    for _ in 0..40 {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match open_capture(monitor) {
            Ok(opened) => return Ok(opened),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("sharing was stopped")))
}

/// Shares until stopped (`Ok`) or until capture has to be set up again (`Err`).
fn share(
    tx: &mpsc::Sender<HostEvent>,
    stop: &AtomicBool,
    keyframe: &AtomicBool,
    screen: &Mutex<ScreenRect>,
    choices: &Mutex<Choices>,
) -> Result<Ended> {
    let chosen = *choices.lock().unwrap_or_else(|e| e.into_inner());
    let (mut capturer, mut showing) = open_capture(chosen.monitor)?;
    let mut clipboard_checked = Instant::now();
    let mut desktop_checked = Instant::now();
    // Encoders need even sizes; an odd last row or column is dropped.
    let (w, h) = (capturer.width & !1, capturer.height & !1);
    let mut encoder = Encoder::open_best(EncoderConfig::for_screen(w, h, FPS).with_quality(chosen.quality))?;
    *screen.lock().unwrap_or_else(|e| e.into_inner()) = ScreenRect {
        left: capturer.desktop.left,
        top: capturer.desktop.top,
        right: capturer.desktop.right,
        bottom: capturer.desktop.bottom,
    };
    let started = HostEvent::Started {
        width: w,
        height: h,
        fps: FPS,
        encoder: encoder.name.clone(),
        monitors: capturer.monitors,
        monitor: capturer.monitor,
    };
    if tx.blocking_send(started).is_err() {
        return Ok(Ended::Stopped);
    }

    let mut nv12 = vec![0u8; nv12_len(w as usize, h as usize)];
    let mut have_picture = false;
    let mut need_key = true;
    let mut cursor = "";
    let clock = Instant::now();
    let frame_time = Duration::from_micros(1_000_000 / FPS as u64);
    let mut next_due = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        if tx.is_closed() {
            return Ok(Ended::Stopped);
        }
        if *choices.lock().unwrap_or_else(|e| e.into_inner()) != chosen {
            return Ok(Ended::NewChoices);
        }
        if clipboard_checked.elapsed() > Duration::from_millis(300) {
            clipboard_checked = Instant::now();
            if let Some(text) = crate::clipboard::changed_text() {
                let _ = tx.try_send(HostEvent::Clipboard(text));
            }
        }
        let shape = cursor_kind();
        if shape != cursor {
            cursor = shape;
            let _ = tx.try_send(HostEvent::Cursor(shape));
        }
        need_key |= keyframe.swap(false, Ordering::Relaxed);

        // The network is behind: wait instead of piling up delay.
        if tx.capacity() == 0 {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        let now = Instant::now();
        if now < next_due {
            std::thread::sleep(next_due - now);
        }

        // The sign-in screen and permission prompts live on another
        // desktop; when Windows switches to one, capture has to follow.
        let mut lost = false;
        if desktop_checked.elapsed() > Duration::from_millis(250) {
            desktop_checked = Instant::now();
            lost = desktop::showing().is_some_and(|name| Some(&name) != showing.as_ref());
        }
        let mut fresh = false;
        if !lost {
            match capturer.next_frame(20, |bgra, stride| {
                bgra_to_nv12(bgra, stride, w as usize, h as usize, &mut nv12);
                fresh = true;
            }) {
                Ok(Captured::Frame) => have_picture = true,
                Ok(Captured::Unchanged) => {}
                Ok(Captured::Lost) | Err(_) => lost = true,
            }
        }
        if lost {
            drop(capturer);
            (capturer, showing) = reopen_capture(stop, chosen.monitor)?;
            if (capturer.width & !1, capturer.height & !1) != (w, h) {
                bail!("the screen size changed");
            }
            tracing::info!(desktop = ?showing, "screen capture moved to the desktop now showing");
            have_picture = false;
            continue;
        }
        // A still screen sends nothing, unless the viewer needs a keyframe.
        if !fresh && !(need_key && have_picture) {
            continue;
        }
        next_due = Instant::now() + frame_time;

        let frames = encoder.encode(&nv12, clock.elapsed().as_micros() as u64, need_key)?;
        for frame in frames {
            if frame.key {
                need_key = false;
            }
            if tx.blocking_send(HostEvent::Frame(frame)).is_err() {
                return Ok(Ended::Stopped);
            }
        }
    }
    Ok(Ended::Stopped)
}
