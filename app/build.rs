use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=icons");
    println!("cargo:rerun-if-changed=build.mjs");
    let built = Command::new("node").arg("build.mjs").status();
    assert!(
        built.is_ok_and(|s| s.success()),
        "could not build the window's page. Install Node, then run `npm ci` in app/"
    );
    tauri_build::build();
}
