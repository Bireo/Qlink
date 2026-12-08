use qlink_sfx_common::{pack_files_to_tar_gz, SfxFooter, SfxMeta};
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    if let Err(e) = run() {
        eprintln!("qlink-sfx-packer error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let mut stub_path: Option<PathBuf> = None;
    let mut ui_exe_path: Option<PathBuf> = None;
    let mut webview_dll_path: Option<PathBuf> = None;
    let mut app_exe_path: Option<PathBuf> = None;
    let mut bin_dir: Option<PathBuf> = None;
    let mut version = String::from("2.0.1");
    let mut out_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--stub" => {
                i += 1;
                stub_path = args.get(i).map(PathBuf::from);
            }
            "--ui-exe" => {
                i += 1;
                ui_exe_path = args.get(i).map(PathBuf::from);
            }
            "--webview-dll" => {
                i += 1;
                webview_dll_path = args.get(i).map(PathBuf::from);
            }
            "--app-exe" => {
                i += 1;
                app_exe_path = args.get(i).map(PathBuf::from);
            }
            "--bin-dir" => {
                i += 1;
                bin_dir = args.get(i).map(PathBuf::from);
            }
            "--version" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    version = v.trim().to_string();
                }
            }
            "--out" => {
                i += 1;
                out_path = args.get(i).map(PathBuf::from);
            }
            other => return Err(format!("未知参数: {other}")),
        }
        i += 1;
    }

    let stub_path = stub_path.ok_or("缺少 --stub")?;
    let ui_exe_path = ui_exe_path.ok_or("缺少 --ui-exe")?;
    let webview_dll_path = webview_dll_path.ok_or("缺少 --webview-dll")?;
    let app_exe_path = app_exe_path.ok_or("缺少 --app-exe")?;
    let bin_dir = bin_dir.ok_or("缺少 --bin-dir")?;
    let out_path = out_path.ok_or("缺少 --out")?;

    let stub_bytes = fs::read(&stub_path)
        .map_err(|e| format!("读取 stub ({}) 失败: {e}", stub_path.display()))?;

    let boot_items = vec![
        ("qlink-setup-ui.exe".to_string(), ui_exe_path),
        ("WebView2Loader.dll".to_string(), webview_dll_path.clone()),
    ];
    let (boot_gz, _boot_uncomp, boot_sha) = pack_files_to_tar_gz(&boot_items)?;

    let mut app_items = vec![
        ("Qlink.exe".to_string(), app_exe_path),
        ("WebView2Loader.dll".to_string(), webview_dll_path),
    ];

    for entry in fs::read_dir(&bin_dir)
        .map_err(|e| format!("读取 bin 目录 ({}) 失败: {e}", bin_dir.display()))?
    {
        let entry = entry.map_err(|e| format!("遍历 bin 目录失败: {e}"))?;
        let p = entry.path();
        if p.is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            app_items.push((format!("bin/{name}"), p));
        }
    }

    let (app_gz, app_uncomp, app_sha) = pack_files_to_tar_gz(&app_items)?;

    let meta = SfxMeta {
        version: version.clone(),
        app_uncompressed_bytes: app_uncomp,
        app_sha256: app_sha,
        boot_sha256: boot_sha,
        is_uninstaller: false,
    };
    let meta_bytes =
        serde_json::to_vec(&meta).map_err(|e| format!("序列化 meta 失败: {e}"))?;

    let boot_offset = stub_bytes.len() as u64;
    let boot_len = boot_gz.len() as u64;
    let app_offset = boot_offset + boot_len;
    let app_len = app_gz.len() as u64;
    let meta_offset = app_offset + app_len;
    let meta_len = meta_bytes.len() as u64;

    let footer = SfxFooter {
        boot_offset,
        boot_len,
        app_offset,
        app_len,
        meta_offset,
        meta_len,
    };

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败: {e}"))?;
    }
    let mut out = File::create(&out_path)
        .map_err(|e| format!("创建输出文件 ({}) 失败: {e}", out_path.display()))?;
    out.write_all(&stub_bytes).map_err(|e| format!("写入 stub 失败: {e}"))?;
    out.write_all(&boot_gz).map_err(|e| format!("写入 boot 段失败: {e}"))?;
    out.write_all(&app_gz).map_err(|e| format!("写入 app 段失败: {e}"))?;
    out.write_all(&meta_bytes).map_err(|e| format!("写入 meta 段失败: {e}"))?;
    out.write_all(&footer.to_bytes())
        .map_err(|e| format!("写入 footer 失败: {e}"))?;
    out.flush().map_err(|e| format!("刷新输出失败: {e}"))?;

    let total = meta_offset + meta_len + 56;
    println!(
        "Packed Qlink v{} setup -> {} ({:.2} MB; boot {:.2} MB, app {:.2} MB compressed / {:.2} MB raw)",
        version,
        out_path.display(),
        total as f64 / (1024.0 * 1024.0),
        boot_len as f64 / (1024.0 * 1024.0),
        app_len as f64 / (1024.0 * 1024.0),
        app_uncomp as f64 / (1024.0 * 1024.0),
    );
    Ok(())
}
