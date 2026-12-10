//! End-to-end tests: GP-GL jobs run through the firmware on the simulated board.

use cc100::sim::{run, Options, Output};

fn job(gpgl: &[u8]) -> Output {
    let out = run(gpgl.to_vec(), Options::default());
    assert!(!out.timed_out, "plotter did not go idle");
    out
}

fn bbox(out: &Output) -> (f64, f64, f64, f64) {
    let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in out.paths_mm().iter().flatten() {
        b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
    }
    b
}

#[test]
fn square() {
    let out = job(b"M0,0D2000,0D2000,2000D0,2000D0,0\x03");
    let paths = out.paths_mm();
    assert_eq!(paths.len(), 1);
    let p = &paths[0];
    assert_eq!(p.len(), 5, "{p:?}");
    assert_eq!(p[0], p[4], "path is closed");
    let (x0, y0, x1, y1) = bbox(&out);
    // 2000 units of 0.05 mm; X carries the factory distance correction of +0.7 %
    assert!((x1 - x0 - 100.7).abs() < 0.06, "width {}", x1 - x0);
    assert!((y1 - y0 - 100.0).abs() < 0.06, "height {}", y1 - y0);
}

#[test]
fn pen_up_moves_are_not_drawn() {
    let out = job(b"M100,100D200,100M300,100D400,100\x03");
    let paths = out.paths_mm();
    assert_eq!(paths.len(), 2);
    for p in &paths {
        assert_eq!(p.len(), 2);
    }
}

#[test]
fn dashed_line() {
    // user line type: 40 down, then up for the rest of the 100-unit pitch
    let out = job(b"L100,1,40,80,M100,100,D400,100\x03");
    let paths = out.paths_mm();
    assert_eq!(paths.len(), 3, "{paths:?}");
    for p in &paths {
        let len = p[1].0 - p[0].0;
        assert!((len - 2.0).abs() < 0.1, "dash length {len}");
    }
}

#[test]
fn version_reply() {
    let out = job(b"FG\x03");
    assert_eq!(out.replies, b"V2.30    \x03");
}

#[test]
fn serial_input() {
    let out = run(
        b"M100,100D200,100\x03".to_vec(),
        Options {
            usb: false,
            ..Options::default()
        },
    );
    assert!(!out.timed_out);
    assert_eq!(out.paths_mm().len(), 1);
}

#[test]
fn rom_demo_job() {
    // the GP-GL job stored in the ROM, sent by a host: a box net of about 245 x 157 mm
    let out = job(cc100::rom::DEMO_JOB);
    assert_eq!(out.paths_mm().len(), 180);
    let (x0, y0, x1, y1) = bbox(&out);
    assert!((x1 - x0 - 244.4).abs() < 1.0, "width {}", x1 - x0);
    assert!((y1 - y0 - 155.75).abs() < 1.0, "height {}", y1 - y0);
}
