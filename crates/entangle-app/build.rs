fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Weak-link macOS frameworks that contain symbols introduced after macOS 11.0
        // so the binary launches cleanly on macOS 11.7.11+ (Big Sur) while still using
        // ScreenCaptureKit (12.3+), CVBufferCopyAttachment (12.0+), and CoreAudio Process Tap (14.2+)
        // on newer macOS versions via runtime version guards in `entangle-media`.
        println!("cargo:rustc-link-arg-bin=entangle-app=-Wl,-weak_framework,ScreenCaptureKit");
        println!("cargo:rustc-link-arg-bin=entangle-app=-Wl,-weak_framework,CoreVideo");
        println!("cargo:rustc-link-arg-bin=entangle-app=-Wl,-weak_framework,CoreAudio");
    }

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        res.set("ProductName", "Computer Entangle");
        res.set("FileDescription", "Computer Entangle Remote Desktop");
        res.set(
            "LegalCopyright",
            "Copyright (c) Computer Entangle Contributors",
        );
        // Enable Per-Monitor V2 DPI awareness so mouse injection & video canvas stay crisp on Windows.
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>"#,
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=failed to embed Windows resources: {e}");
        }
    }
}
