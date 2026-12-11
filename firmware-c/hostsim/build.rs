//! Build the C firmware for the host (`make host` in the parent directory) and link it.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let status = Command::new("make")
        .arg("-C")
        .arg(&dir)
        .arg("host")
        .status()
        .expect("run make");
    assert!(status.success(), "make host failed");
    println!(
        "cargo:rustc-link-search=native={}",
        dir.join("build/host").display()
    );
    println!("cargo:rustc-link-lib=static=cc100");
    println!("cargo:rerun-if-changed={}", dir.join("src").display());
    println!("cargo:rerun-if-changed={}", dir.join("include").display());
}
