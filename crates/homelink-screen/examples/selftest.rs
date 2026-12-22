//! Development check: capture -> encode -> decode on this PC, saving the last
//! decoded picture at quarter size.
//!     cargo run --release -p homelink-screen --example selftest -- out.png

fn main() -> anyhow::Result<()> {
    homelink_screen::init_process();
    let report = homelink_screen::selftest::run(std::time::Duration::from_secs(3))?;
    for line in report.lines() {
        println!("{line}");
    }
    if let Some(path) = std::env::args().nth(1) {
        let (w, h) = (report.width as usize, report.height as usize);
        let (sw, sh) = (w / 4, h / 4);
        let mut small = vec![0u8; sw * sh * 4];
        for y in 0..sh {
            for x in 0..sw {
                let from = (y * 4 * w + x * 4) * 4;
                small[(y * sw + x) * 4..(y * sw + x) * 4 + 4]
                    .copy_from_slice(&report.last_picture[from..from + 4]);
            }
        }
        let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
        let mut encoder = png::Encoder::new(file, sw as u32, sh as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&small)?;
        println!("saved {path}");
    }
    Ok(())
}
