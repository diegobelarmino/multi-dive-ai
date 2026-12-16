//! Manual probe: `cargo run -p mda-win --example capture_probe -- out.jpg`
//!
//! Captures the primary monitor twice (cold + warm), prints diagnostics and
//! optionally writes the JPEG for visual inspection.

use mda_platform::CaptureConfig;
use mda_win::WindowsCapture;
use std::time::Instant;

fn main() {
    let out_path = std::env::args().nth(1);
    let mut capture = WindowsCapture::new();
    let monitors = match capture.list_monitors() {
        Ok(monitors) => monitors,
        Err(err) => {
            eprintln!("monitor enumeration failed: {err}");
            std::process::exit(1);
        }
    };
    println!("monitors={}", monitors.len());
    for monitor in &monitors {
        println!(
            "  id={} name={:?} rect=({}, {}) {}x{} primary={}",
            monitor.id,
            monitor.name,
            monitor.x,
            monitor.y,
            monitor.width,
            monitor.height,
            monitor.primary
        );
    }

    let config = CaptureConfig::default();
    for attempt in 1..=2 {
        let started = Instant::now();
        match capture.capture_encoded(None, &config) {
            Ok(frame) => {
                println!(
                    "capture#{attempt}: backend={:?} source={}x{} encoded={}x{} jpeg={} bytes internal_ms={} total_ms={}",
                    frame.backend,
                    frame.source_width,
                    frame.source_height,
                    frame.width,
                    frame.height,
                    frame.jpeg.len(),
                    frame.duration_ms,
                    started.elapsed().as_millis()
                );
                if attempt == 1 {
                    if let Some(path) = &out_path {
                        std::fs::write(path, &frame.jpeg).expect("write jpeg");
                        println!("wrote={path}");
                    }
                }
            }
            Err(err) => {
                eprintln!("capture#{attempt} failed: {err}");
                if attempt == 2 {
                    std::process::exit(1);
                }
            }
        }
    }
}
