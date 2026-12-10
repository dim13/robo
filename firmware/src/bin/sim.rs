//! Run a GP-GL job on the simulated CC100 and write the pen-down paths as SVG.
//!
//! ```text
//! cc100-sim [-demo] [-serial] [-o out.svg] [job.plt]
//! ```
//!
//! The job is read from the file or from stdin. Replies go to stderr. `CC100_TRACE=1` logs
//! pen changes, timer starts and motor positions.

use std::io::Read;
use std::process;

use cc100::sim::{run, Options};

fn main() {
    let mut opts = Options {
        echo: true,
        ..Options::default()
    };
    let mut out = None;
    let mut file = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-demo" => opts.demo = true,
            "-serial" => opts.usb = false,
            "-o" => out = args.next(),
            "-h" | "-help" => {
                eprintln!("usage: cc100-sim [-demo] [-serial] [-o out.svg] [job.plt]");
                process::exit(2);
            }
            _ => file = Some(a),
        }
    }
    let mut input = Vec::new();
    match &file {
        Some(f) => {
            input = std::fs::read(f).unwrap_or_else(|e| {
                eprintln!("cc100-sim: {f}: {e}");
                process::exit(1)
            })
        }
        None if !opts.demo => {
            std::io::stdin()
                .read_to_end(&mut input)
                .expect("read stdin");
        }
        None => {}
    }
    let res = run(input, opts);
    let svg = res.svg();
    match &out {
        Some(path) => std::fs::write(path, svg).unwrap_or_else(|e| {
            eprintln!("cc100-sim: {path}: {e}");
            process::exit(1)
        }),
        None => print!("{svg}"),
    }
    eprintln!(
        "cc100-sim: {:.3} s simulated, {} half-steps, {} pen-down paths{}",
        res.seconds,
        res.half_steps,
        res.paths.len(),
        if res.timed_out {
            " (time limit reached)"
        } else {
            ""
        }
    );
    process::exit(if res.timed_out { 1 } else { 0 })
}
