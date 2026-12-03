fn main() {
    println!("cargo:rerun-if-changed=../icons/icon.ico");
    println!("cargo:rerun-if-changed=../ui/index.html");
    println!("cargo:rerun-if-changed=../ui/style.css");
    println!("cargo:rerun-if-changed=../ui/app.js");

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
    let src_ico = std::path::Path::new("../icons/icon.ico");
    let dst_ico = out_dir.join("qlink_setup_ui_icon.ico");
    if src_ico.exists() {
        let _ = std::fs::copy(src_ico, &dst_ico);
    }

    let win_attrs = tauri_build::WindowsAttributes::new().window_icon_path(dst_ico);
    let attrs = tauri_build::Attributes::new().windows_attributes(win_attrs);
    tauri_build::try_build(attrs).expect("failed to run tauri-build for setup-ui");
}
