//! Development check: captures the primary monitor once and saves it as a PNG.
//!     cargo run --release -p homelink-screen --example capture_png -- out.png

use std::time::Instant;

use homelink_screen::capture::{Captured, Capturer};

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).unwrap_or_else(|| "capture.png".into());
    homelink_screen::init_process();
    let mut capturer = Capturer::new()?;
    println!("desktop rect: {:?}", capturer.desktop);
    println!("{}x{} on {}", capturer.width, capturer.height, capturer.adapter_name);
    let (w, h) = (capturer.width as usize, capturer.height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    let started = Instant::now();
    let mut frames = 0;
    // The first frame is always delivered; later ones only when the screen changes.
    while started.elapsed().as_secs() < 2 {
        let got = capturer.next_frame(100, |bgra, stride| {
            for y in 0..h {
                for x in 0..w {
                    let p = &bgra[y * stride + x * 4..];
                    rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[p[2], p[1], p[0], 255]);
                }
            }
        })?;
        if matches!(got, Captured::Frame) {
            frames += 1;
        }
    }
    println!("{frames} changed frames in 2 s");
    // Saved at quarter size; enough to see that the picture is right.
    let (sw, sh) = (w / 4, h / 4);
    let mut small = vec![0u8; sw * sh * 4];
    for y in 0..sh {
        for x in 0..sw {
            let from = (y * 4 * w + x * 4) * 4;
            small[(y * sw + x) * 4..(y * sw + x) * 4 + 4].copy_from_slice(&rgba[from..from + 4]);
        }
    }
    let (rgba, w, h) = (small, sw, sh);
    let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
    let mut encoder = png::Encoder::new(file, w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&rgba)?;
    println!("saved {path}");
    Ok(())
}
