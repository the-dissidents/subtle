fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    // On Intel Mac (`x86_64-apple-darwin`, the x86_64 slice of `universal-apple-darwin` in `build-macos.sh`),
    // `ort-sys` does not ship prebuilt static binaries, so we compile a lightweight native macOS Vision.framework
    // bridge while Apple Silicon (`aarch64-apple-darwin`) uses static ONNX Runtime + CoreML hardware acceleration.
    if target_os == "macos" && target_arch == "x86_64" {
        println!("cargo:rerun-if-changed=src/ocr/macos_vision.m");
        cc::Build::new()
            .file("src/ocr/macos_vision.m")
            .flag("-fobjc-arc")
            .compile("subtle_macos_vision");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=Vision");
    }

    tauri_build::build();
}
