//! Where the program finds the Swift runtime, and that it may use the window server at the login window.

use std::process::Command;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    // Without this empty section the window server refuses parts of its API to a program there. Apple's own Screen Sharing
    // agent has it too.
    println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__CGPreLoginApp,__cgpreloginapp,/dev/null");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    // libswift_Concurrency.dylib may only be in Xcode. The build script of the crate that needs it can't say so for this
    // program.
    let Ok(xcode) = Command::new("xcode-select").arg("-p").output() else { return };
    let xcode = String::from_utf8_lossy(&xcode.stdout).trim().to_owned();
    for slice in ["swift-5.5", "swift"] {
        println!(
            "cargo:rustc-link-arg=-Wl,-rpath,{xcode}/Toolchains/XcodeDefault.xctoolchain/usr/lib/{slice}/macosx"
        );
    }
}
