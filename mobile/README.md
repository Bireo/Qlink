# Qlink Mobile Clients (Android & iOS) — Option A 原生高性能架构

移动端通过统一的零开销 **C-ABI 核心库** [`crates/qlink-mobile-ffi`](../crates/qlink-mobile-ffi) 复用全部 Rust 网络与媒体核心（`qlink-core` / `qlink-net` / `qlink-media`：四级免费直连/IPv6/P2P/备用中转、E2EE QUIC、自适应 RS-FEC、48kHz IMA-ADPCM 音频解码与发送端遥测反馈），界面与视频硬解渲染全部采用平台原生零拷贝栈以实现最低延迟与最低发热。

## 共享 C-ABI 核心 (`crates/qlink-mobile-ffi`)
- **头文件**: [`crates/qlink-mobile-ffi/include/qlink_mobile.h`](../crates/qlink-mobile-ffi/include/qlink_mobile.h)（已同步至 Android `cpp/` 与 iOS `QlinkCore/` 目录）
- **核心接口**: `qlink_client_create` / `qlink_client_device_id` / `qlink_client_connect` / `qlink_client_send_mouse_*` / `qlink_client_send_key` / `qlink_client_send_text` / `qlink_client_send_gamepad` / `qlink_client_request_idr` / `qlink_client_disconnect` / `qlink_client_destroy`
- **桌面端 E2E 自测**: `cargo test -p qlink-mobile-ffi`（无需真机即可验证完整 C-ABI 建连、UTF-8 文本输入、RS-FEC 视频帧回调与 48kHz PCM 音频回调）

---

## Android (`mobile/android`)
- **架构**: Kotlin + Jetpack Compose + CMake JNI (`qlink_jni.c`) + `libqlink_mobile_ffi.so`
- **视频硬解渲染**: [`H264SurfaceDecoder.kt`](android/app/src/main/java/io/qlink/viewer/H264SurfaceDecoder.kt) — `MediaCodec` (`KEY_LOW_LATENCY = 1` + 厂商低延迟扩展) 直接绑定 `SurfaceView`（零 CPU 拷贝）
- **低延迟音频**: [`LowLatencyAudioPlayer.kt`](android/app/src/main/java/io/qlink/viewer/LowLatencyAudioPlayer.kt) — `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`, 48kHz stereo PCM)
- **交互与手势**: [`MainActivity.kt`](android/app/src/main/java/io/qlink/viewer/MainActivity.kt) — 触控板/直点双模式手势、缩放、快捷键栏与 UTF-8 软键盘文本注入

### Android 编译步骤
1. 安装 `cargo-ndk` 与 Android NDK（设置 `ANDROID_NDK_HOME`），并添加目标：
   ```bash
   rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
   ```
2. 编译 Rust 核心动态库到 `jniLibs/`：
   ```bash
   bash mobile/android/build-rust-android.sh
   ```
3. 用 **Android Studio** 打开 `mobile/android`，直接 Run 到真机或模拟器。

---

## iOS (`mobile/ios`)
- **架构**: Swift + SwiftUI + C Module Map (`QlinkCore/module.modulemap`) + `QlinkCore.xcframework`
- **视频硬解渲染**: [`H264DisplayLayerView.swift`](ios/QlinkViewer/H264DisplayLayerView.swift) — Annex-B 转 AVCC，`CMSampleBuffer` 直送 `AVSampleBufferDisplayLayer`（VideoToolbox 硬解 + 原生 120Hz ProMotion 零拷贝上屏）
- **低延迟音频**: [`LowLatencyAudioEngine.swift`](ios/QlinkViewer/LowLatencyAudioEngine.swift) — `AVAudioEngine` + `AVAudioPlayerNode` (48kHz stereo Float32)
- **交互与手势**: [`RemoteDesktopView.swift`](ios/QlinkViewer/RemoteDesktopView.swift) — 触控板/直点双模式手势、连接配置面板与快捷输入栏

### iOS 编译步骤（需 macOS + Xcode）
1. 添加 Apple 交叉编译目标：
   ```bash
   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
   ```
2. 编译静态库并打包 `QlinkCore.xcframework`：
   ```bash
   bash mobile/ios/build-rust-ios.sh
   ```
3. 在 Xcode 中新建 iOS App 工程，拖入 `mobile/ios/QlinkViewer/` 源码、引入 `QlinkCore.xcframework` 并设置 `SWIFT_INCLUDE_PATHS` 指向 `mobile/ios/QlinkCore`。
