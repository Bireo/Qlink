fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/icon.png");
    println!("cargo:rerun-if-changed=nsis-hooks.nsh");
    println!("cargo:rerun-if-env-changed=QLINK_BUILD_VERSION");

    // Copy icon.ico into OUT_DIR (which resides on an ASCII path under CARGO_TARGET_DIR)
    // so MinGW `windres.exe` never receives non-ASCII source directory paths.
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
    let src_ico = std::path::Path::new("icons/icon.ico");
    let dst_ico = out_dir.join("qlink_icon.ico");
    if src_ico.exists() {
        let _ = std::fs::copy(src_ico, &dst_ico);
    }

    let manifest = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
    </application>
  </compatibility>
</assembly>"#;

    let win_attrs = tauri_build::WindowsAttributes::new()
        .window_icon_path(dst_ico)
        .app_manifest(manifest);
    let attrs = tauri_build::Attributes::new().windows_attributes(win_attrs);
    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
