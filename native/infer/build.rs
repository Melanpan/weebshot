fn main() {
    // Find the ONNX Runtime / Dawn shared libraries that ship next to the binary, so the
    // packaged folder works without LD_LIBRARY_PATH.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }
}
