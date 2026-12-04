fn main() {
    println!("cargo:rerun-if-changed=../icons/icon.ico");
    #[cfg(windows)]
    {
        let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
        let src_ico = std::path::Path::new("../icons/icon.ico");
        let dst_ico = out_dir.join("qlink_setup_icon.ico");
        if src_ico.exists() {
            let _ = std::fs::copy(src_ico, &dst_ico);
        }

        let mut res = tauri_winres::WindowsResource::new();
        if dst_ico.exists() {
            res.set_icon(dst_ico.to_string_lossy().as_ref());
        }
        res.set("ProductName", "Qlink");
        res.set("FileDescription", "Qlink 安装与更新程序");
        res.set("CompanyName", "Qlink");
        res.set("LegalCopyright", "Copyright © Qlink");
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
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
</assembly>"#,
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=setup-stub winres compile warning: {e}");
        }
    }
}
