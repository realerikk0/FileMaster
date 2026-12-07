fn main() {
    #[cfg(feature = "desktop")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/remote/native/macos_bridge.m");
        cc::Build::new()
            .file("src/remote/native/macos_bridge.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .flag("-mmacosx-version-min=12.0")
            .compile("filemaster_remote_capture");
        for framework in ["AppKit", "ApplicationServices", "CoreMedia", "CoreVideo"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        // ScreenCaptureKit did not exist on macOS 12.0. The bridge also guards
        // every reference with @available, so transfer/controller use still works.
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    }
    #[cfg(feature = "desktop")]
    tauri_build::build()
}
