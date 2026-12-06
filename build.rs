use std::{env, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=qpa/qwindows_headless.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out = env::var_os("OUT_DIR").unwrap();
        let status = Command::new(env::var_os("RUSTC").unwrap())
            .args([
                "--edition=2021",
                "--crate-type=cdylib",
                "-C",
                "opt-level=2",
                "--target",
            ])
            .arg(env::var_os("TARGET").unwrap())
            .args(["qpa/qwindows_headless.rs", "-o"])
            .arg(Path::new(&out).join("qwindows.dll"))
            .status()
            .expect("launch rustc for the headless QPA plugin");
        assert!(
            status.success(),
            "headless QPA plugin build failed: {status}"
        );
    }
}
