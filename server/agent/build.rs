//! Where the program finds the Swift runtime, and that it may use the window server at the login window. See
//! ../../macrdp-kerberos/build.rs.

use std::process::Command;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__CGPreLoginApp,__cgpreloginapp,/dev/null");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    let Ok(xcode) = Command::new("xcode-select").arg("-p").output() else { return };
    let xcode = String::from_utf8_lossy(&xcode.stdout).trim().to_owned();
    for slice in ["swift-5.5", "swift"] {
        println!(
            "cargo:rustc-link-arg=-Wl,-rpath,{xcode}/Toolchains/XcodeDefault.xctoolchain/usr/lib/{slice}/macosx"
        );
    }
}
