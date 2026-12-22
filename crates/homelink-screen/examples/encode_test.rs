//! Development check: captures the screen for a few seconds and encodes it.
//!     cargo run --release -p homelink-screen --example encode_test -- [out.h264]

use std::io::Write;
use std::time::Instant;

use homelink_screen::capture::{Captured, Capturer};
use homelink_screen::convert::{bgra_to_nv12, nv12_len};
use homelink_screen::encoder::{Encoder, EncoderConfig};

fn main() -> anyhow::Result<()> {
    homelink_screen::init_process();
    let mut out = std::env::args().nth(1).map(std::fs::File::create).transpose()?;
    let mut capturer = Capturer::new()?;
    let (w, h) = (capturer.width as usize & !1, capturer.height as usize & !1);
    let config = EncoderConfig::for_screen(w as u32, h as u32, 60);
    let opened = Instant::now();
    let mut encoder = Encoder::open_best(config)?;
    println!(
        "{w}x{h}, {} Mbit/s, encoder: {} (hardware: {}), opened in {:?}",
        config.bitrate / 1_000_000, encoder.name, encoder.hardware, opened.elapsed()
    );

    let mut nv12 = vec![0u8; nv12_len(w, h)];
    let (mut frames, mut bytes, mut keys) = (0u32, 0usize, 0u32);
    let (mut convert_ms, mut encode_ms) = (0f64, 0f64);
    let started = Instant::now();
    while started.elapsed().as_secs() < 3 {
        let mut converted = false;
        let t = Instant::now();
        let got = capturer.next_frame(16, |bgra, stride| {
            bgra_to_nv12(bgra, stride, w, h, &mut nv12);
            converted = true;
        })?;
        // Encode at a steady rate even when the screen is still, to measure speed.
        if !matches!(got, Captured::Frame) && frames == 0 {
            continue;
        }
        if converted {
            convert_ms += t.elapsed().as_secs_f64() * 1000.0;
        }
        let t = Instant::now();
        for frame in encoder.encode(&nv12, started.elapsed().as_micros() as u64, false)? {
            frames += 1;
            bytes += frame.data.len();
            keys += frame.key as u32;
            if let Some(file) = &mut out {
                file.write_all(&frame.data)?;
            }
        }
        encode_ms += t.elapsed().as_secs_f64() * 1000.0;
    }
    let secs = started.elapsed().as_secs_f64();
    println!(
        "{frames} frames in {secs:.1} s = {:.0} fps, {keys} keyframes, {:.1} Mbit/s",
        frames as f64 / secs, bytes as f64 * 8.0 / secs / 1e6
    );
    println!(
        "per frame: convert {:.2} ms, encode {:.2} ms",
        convert_ms / frames.max(1) as f64, encode_ms / frames.max(1) as f64
    );
    Ok(())
}
