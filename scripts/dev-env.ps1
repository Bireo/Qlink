# Helper script to configure the local ASCII GNU Rust toolchain on Windows
# Usage: . .\scripts\dev-env.ps1; cargo test --workspace
$env:CARGO_HOME = "D:\Tool\cargo-ascii"
$env:CARGO_TARGET_DIR = "D:\Tool\qlink-target"
$env:PATH = "D:\Tool\binutils\mingw64\bin;D:\Tool\rust-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;D:\Tool\rust-gnu\bin;$env:PATH"
$env:CC_x86_64_pc_windows_gnu = "D:\Tool\binutils\mingw64\bin\gcc.exe"
$env:AR_x86_64_pc_windows_gnu = "D:\Tool\binutils\mingw64\bin\ar.exe"
$inc = "D:\Tool\cargo-ascii\qlink-inc"
New-Item -ItemType Directory -Force -Path $inc | Out-Null
Copy-Item -Force "$PSScriptRoot\freestanding-inc\*.h" $inc
$env:C_INCLUDE_PATH = $inc
Write-Host "Qlink dev environment ready (CARGO_HOME=$env:CARGO_HOME)" -ForegroundColor Green
