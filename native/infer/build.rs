fn main() {
    // Find the ONNX Runtime / Dawn shared libraries that ship with the binary, so packaged
    // builds work without LD_LIBRARY_PATH / DYLD_LIBRARY_PATH: next to it on Linux (and in
    // `target/`), in the app bundle's Frameworks folder on macOS.
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN"),
        Ok("macos") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path");
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path/../Frameworks");
            link_clang_runtime();
        }
        _ => {}
    }
}

/// ONNX Runtime's prebuilt objects use `@available` checks, which call
/// `__isPlatformVersionAtLeast` from clang's runtime; Rust links with `-nodefaultlibs`, so link
/// `libclang_rt.osx.a` from the active toolchain explicitly.
fn link_clang_runtime() {
    let output = std::process::Command::new("xcrun")
        .args(["clang", "-print-resource-dir"])
        .output()
        .expect("xcrun clang (the Xcode command line tools) is needed to build on macOS");
    let resource_dir = String::from_utf8(output.stdout).expect("UTF-8 path");
    let lib_dir = std::path::Path::new(resource_dir.trim()).join("lib/darwin");
    assert!(
        lib_dir.join("libclang_rt.osx.a").exists(),
        "libclang_rt.osx.a not found in {}",
        lib_dir.display()
    );
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=clang_rt.osx");
}
