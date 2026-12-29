# Contributing to Qlink

Thank you for contributing to Qlink. Before opening a pull request, read [AGENTS.md](AGENTS.md) and [docs/RELEASE_RULES.md](docs/RELEASE_RULES.md) — those rules govern release artifact hosting, update manifests, and cross-platform packaging invariants.

## Prerequisites

- **Core (Rust)**: Rust Stable (2021 edition, `rustup`)
- **Desktop UI**: Node.js >= 20 and npm (`apps/desktop`, Tauri v2)
- **Windows Host / Viewer**: Windows 10/11 x64, MSVC Build Tools, WebView2 Runtime, NSIS 3.x (for installer packaging)
- **Android**: Android SDK / NDK, Gradle, `cargo-ndk` (ARM64 with 16KB page alignment)
- **iOS / macOS**: macOS with Xcode 26+ (`iphoneos26+` SDK required for native Liquid Glass `.glassEffect`; Universal `x86_64 + arm64` for macOS)

## Local Verification

Run the Rust workspace test suite and desktop security regressions before submitting a PR:

```powershell
# Full Rust workspace unit & end-to-end tests
cargo test --workspace --release -- --test-threads=1

# Desktop frontend build and security regression tests
npm --prefix apps/desktop ci
npm --prefix apps/desktop run build
npm --prefix apps/desktop run test:security
```

When touching video capture, codec, FEC, or input paths, verify zero warnings in `--release` builds and attach local test output in the PR description.

## Coding & Release Rules

- **No credentials in repo**: Never commit SSH keys, passwords, API tokens, or signing secrets.
- **Release distribution**: All platform installers, `SHA256SUMS.txt`, `update-manifest.json`, and `altstore-source.json` belong exclusively on GitHub Releases — never point client updaters or download links to self-hosted binary paths.
- **Keep changes scoped**: Prefer small, focused commits with clear motivation and reproducible test cases.

## Pull Request Process

1. Fork the repository and branch from `main`.
2. Make focused changes following existing crate boundaries (`crates/qlink-*`, `apps/desktop`, `mobile/`).
3. Run the verification commands above and confirm all tests pass.
4. Open a PR using the repository template and link any related issue.
