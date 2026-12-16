//! Manual probe: `cargo run -p mda-win --example uia_probe`
//!
//! Takes a bounded UI Automation snapshot of the current external foreground
//! window and prints it to stdout. Never injects input or reads values.

use mda_win::input::external_foreground_target;
use mda_win::uia::snapshot_target;

fn main() {
    let Some(target) = external_foreground_target() else {
        eprintln!("no external foreground window");
        std::process::exit(1);
    };
    match snapshot_target(&target, 4, 80) {
        Ok(snapshot) => println!("{snapshot:#?}"),
        Err(err) => {
            eprintln!("snapshot failed: {err}");
            std::process::exit(1);
        }
    }
}
