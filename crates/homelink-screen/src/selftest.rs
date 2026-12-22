//! Runs the whole video path on one PC: capture, encode, decode. It answers
//! "can this PC share its screen, with which encoder, and how fast?" without
//! needing a second PC.

use std::time::{Duration, Instant};

use anyhow::Result;

use crate::capture::{Captured, Capturer};
use crate::convert::{bgra_to_nv12, nv12_len};
use crate::decoder::Decoder;
use crate::encoder::{Encoder, EncoderConfig};

pub struct Report {
    pub width: u32,
    pub height: u32,
    pub adapter: String,
    pub encoder: String,
    pub hardware: bool,
    pub with_device: bool,
    /// Encoders tried first and why each was not used.
    pub rejected: Vec<String>,
    pub seconds: f64,
    pub captured: u32,
    pub encoded: u32,
    pub decoded: u32,
    pub mbit_per_sec: f64,
    pub capture_ms: f64,
    pub encode_ms: f64,
    pub decode_ms: f64,
    /// The last decoded picture (RGBA), to check by eye that it is correct.
    pub last_picture: Vec<u8>,
}

impl Report {
    pub fn lines(&self) -> Vec<String> {
        let per = |total: f64, n: u32| total / n.max(1) as f64;
        let mut lines = vec![format!("screen: {}x{} on {}", self.width, self.height, self.adapter)];
        for problem in &self.rejected {
            lines.push(format!("not usable: {problem}"));
        }
        lines.extend([
            format!(
                "encoder: {} ({}{})",
                self.encoder,
                if self.hardware { "hardware" } else { "software" },
                if self.with_device { ", with a graphics device" } else { "" }
            ),
            format!(
                "{} frames encoded and {} decoded in {:.1} s = {:.0} fps, {:.1} Mbit/s",
                self.encoded,
                self.decoded,
                self.seconds,
                self.encoded as f64 / self.seconds,
                self.mbit_per_sec
            ),
            format!(
                "time per frame: capture+convert {:.1} ms, encode {:.1} ms, decode+convert {:.1} ms",
                per(self.capture_ms, self.captured),
                per(self.encode_ms, self.encoded),
                per(self.decode_ms, self.decoded)
            ),
        ]);
        lines
    }
}

pub fn run(duration: Duration) -> Result<Report> {
    let mut capturer = Capturer::new()?;
    let (w, h) = (capturer.width & !1, capturer.height & !1);
    let mut encoder = Encoder::open_best(EncoderConfig::for_screen(w, h, 60))?;
    let mut decoder = Decoder::new(w, h)?;

    let mut nv12 = vec![0u8; nv12_len(w as usize, h as usize)];
    let mut picture = Vec::new();
    let mut report = Report {
        width: w,
        height: h,
        adapter: capturer.adapter_name.clone(),
        encoder: encoder.name.clone(),
        hardware: encoder.hardware,
        with_device: encoder.with_device,
        rejected: encoder.rejected.clone(),
        seconds: 0.0,
        captured: 0,
        encoded: 0,
        decoded: 0,
        mbit_per_sec: 0.0,
        capture_ms: 0.0,
        encode_ms: 0.0,
        decode_ms: 0.0,
        last_picture: Vec::new(),
    };
    let mut bytes = 0usize;
    let started = Instant::now();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;

    while started.elapsed() < duration {
        let t = Instant::now();
        let got = capturer.next_frame(16, |bgra, stride| {
            bgra_to_nv12(bgra, stride, w as usize, h as usize, &mut nv12);
        })?;
        match got {
            Captured::Frame => {
                report.captured += 1;
                report.capture_ms += ms(t);
            }
            // A still screen is encoded again, so the speed is measured either way.
            Captured::Unchanged if report.captured > 0 => {}
            Captured::Unchanged => continue,
            Captured::Lost => anyhow::bail!("the screen was switched during the test"),
        }

        let t = Instant::now();
        let first = report.encoded == 0;
        let frames = encoder.encode(&nv12, started.elapsed().as_micros() as u64, first)?;
        report.encode_ms += ms(t);
        for frame in frames {
            report.encoded += 1;
            bytes += frame.data.len();
            let t = Instant::now();
            if decoder.decode(&frame.data, frame.ts_us, &mut picture)? {
                report.decoded += 1;
                report.decode_ms += ms(t);
            }
        }
    }
    report.seconds = started.elapsed().as_secs_f64();
    report.mbit_per_sec = bytes as f64 * 8.0 / report.seconds / 1e6;
    report.last_picture = picture;
    Ok(report)
}
