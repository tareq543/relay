use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/relay.rc");
    println!("cargo:rerun-if-changed=assets/relay.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
    let assets = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let rc = assets.join("relay.rc");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let resource = out_dir.join("relay_icon.res");
        let status = Command::new("rc.exe")
            .current_dir(&assets)
            .args(["/nologo", "/fo"])
            .arg(&resource)
            .arg(&rc)
            .status()
            .expect("rc.exe not found. Use an x64 Native Tools Command Prompt with the Windows SDK installed");
        assert!(status.success(), "rc.exe failed with status {status}");
        println!("cargo:rustc-link-arg-bins={}", resource.display());
        return;
    }

    let obj = out_dir.join("relay_icon.o");
    let windres = ["x86_64-w64-mingw32-windres", "llvm-windres", "windres"]
        .into_iter()
        .find(|bin| {
            Command::new(bin)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
        .expect("windres not found on PATH");

    let status = Command::new(windres)
        .arg("-i")
        .arg(&rc)
        .arg("-o")
        .arg(&obj)
        .arg("-O")
        .arg("coff")
        .status()
        .expect("failed to invoke windres");

    assert!(status.success(), "windres failed with status {status}");
    println!("cargo:rustc-link-arg-bins={}", obj.display());
}
