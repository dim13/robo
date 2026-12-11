//! The C firmware must do exactly what the Rust port does: same paths, same replies, same
//! motor steps, same simulated time.
use cc100::sim::Options;

fn compare(name: &str, gpgl: &[u8], opts: Options) {
    let want = cc100::sim::run(gpgl.to_vec(), opts.clone());
    let got = cc100_c::run(gpgl.to_vec(), opts);
    let diff = |what: &str, g: &dyn std::fmt::Debug, w: &dyn std::fmt::Debug| {
        let (g, w) = (format!("{g:?}"), format!("{w:?}"));
        assert!(
            g == w,
            "{name}: {what} differ\n  C:    {:.400}\n  Rust: {:.400}",
            g,
            w
        );
    };
    diff(
        "replies",
        &String::from_utf8_lossy(&got.replies),
        &String::from_utf8_lossy(&want.replies),
    );
    diff("path count", &got.paths.len(), &want.paths.len());
    for (i, (g, w)) in got.paths.iter().zip(&want.paths).enumerate() {
        diff(&format!("path {i}"), g, w);
    }
    diff("half steps", &got.half_steps, &want.half_steps);
    diff("time", &got.seconds, &want.seconds);
    diff("timeout", &got.timed_out, &want.timed_out);
    assert!(!want.timed_out, "{name}: Rust run timed out");
}

fn job(name: &str, gpgl: &[u8]) {
    compare(name, gpgl, Options::default());
}

#[test]
fn moves() {
    job("square", b"M0,0D2000,0D2000,2000D0,2000D0,0\x03");
    job("pen up", b"M100,100D200,100M300,100D400,100\x03");
    job("relative", b"M500,500E100,0E0,100E-100,0E0,-100\x03");
    job("home", b"M800,800D900,900H\x03");
}

#[test]
fn replies() {
    job("version", b"FG\x03");
    job("position", b"M123,456[\x03");
    job("area", b"FU300,300M0,0D300,300\x03");
    job("service peek", b"FPGRFCC1\x03f49152\x03f16384\x03");
}

#[test]
fn line_types() {
    job("dashed", b"L100,1,40,80,M100,100,D400,100\x03");
    job("type 3", b"L3B5M0,0D1000,0D1000,1000\x03");
}

#[test]
fn curves() {
    job("circle", b"M1000,1000W1000,1000,200,200,0,3600\x03");
    job("arc", b"M500,500]500,0,0,900\x03");
    job("curve", b"M0,0Y1,0,0,300,500,600,200,900,900\x03");
}

#[test]
fn shapes() {
    job("ellipse", b"M1000,1000)1000,1000,300,200,0,3600,0\x03");
    job("clip", b"\\0,0>500,500M0,0D1000,1000\x03");
    job("factor", b"&2,1,1M0,0D500,500\x03");
    job("axis", b"X0,100,5\x03");
    job("rotate origin", b"/1000,1000,300M0,0D500,0\x03");
}

#[test]
fn test_plot() {
    // FI: the factory test plot, about 30 simulated minutes
    job("FI", b"FI\x03");
}

#[test]
fn settings() {
    job("speed force", b"!5FX10M0,0D1000,1000\x03");
    job("cutter offset", b"FC18M0,0D1000,0D1000,1000D0,1000D0,0\x03");
    job("rotate", b"FN1M0,0D1000,500\x03");
}

#[test]
fn serial() {
    compare(
        "serial",
        b"M100,100D200,100FG\x03",
        Options {
            usb: false,
            ..Options::default()
        },
    );
}

#[test]
fn rom_demo_job() {
    job("rom demo job", cc100::rom::DEMO_JOB);
}

#[test]
fn key_demo() {
    compare(
        "key demo",
        b"",
        Options {
            demo: true,
            ..Options::default()
        },
    );
}
