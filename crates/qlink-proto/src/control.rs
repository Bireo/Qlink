use prost::Message;

/// Qlink protocol versions and minimum supported peer/client version.
pub const QLINK_PROTOCOL_VERSION_V2: u32 = 2;
pub const QLINK_PROTOCOL_VERSION_V3: u32 = 3;
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u32 = 3;
/// Separated 3-domain telemetry schema (transport_loss / fec_unrecoverable / local_drop).
pub const TELEMETRY_SCHEMA_V2: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum VideoCodec {
    Unspecified = 0,
    H264 = 1,
    H265 = 2,
    Av1 = 3,
    RawBgra = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum ChromaFormat {
    Chroma420 = 0,
    Chroma444 = 1,
}

#[derive(Clone, PartialEq, Message)]
pub struct Hello {
    #[prost(string, tag = "1")]
    pub client_version: String,
    #[prost(string, tag = "2")]
    pub platform: String,
    #[prost(enumeration = "VideoCodec", repeated, tag = "3")]
    pub codecs: Vec<i32>,
    #[prost(bool, tag = "4")]
    pub supports_444: bool,
    #[prost(uint32, tag = "5")]
    pub max_fps: u32,
    #[prost(uint32, tag = "6")]
    pub max_width: u32,
    #[prost(uint32, tag = "7")]
    pub max_height: u32,
    /// Protocol version negotiation: 0/1 = legacy (0x10 video header), 2 = v2.2 (0x11 telemetry + fast input v2).
    #[prost(uint32, tag = "8")]
    pub protocol_version: u32,
    /// Viewer supports native Win32 hardware cursor passthrough when Host sets `FLAG_CURSOR_OMITTED`.
    #[prost(bool, tag = "9")]
    pub supports_hw_cursor_passthrough: bool,
    /// Viewer supports single-pass NV12 SRV + BT.709 + CAS shader presentation.
    #[prost(bool, tag = "10")]
    pub supports_nv12_srv_shader: bool,
    /// Viewer supports dedicated high-priority Bi-Stream 2 (+10) + 0-RTT ordered input datagrams (`0x25..0x27`).
    #[prost(bool, tag = "11")]
    pub supports_fast_input_v2: bool,
    /// Viewer has verified hardware HEVC 4:4:4 decoding support (R13 gate).
    #[prost(bool, tag = "12")]
    pub hevc_444_decode: bool,
    /// Requested session role (0 = Unspecified / auto-assign Controller if free, 1 = Controller, 2 = Viewer).
    #[prost(enumeration = "SessionRole", tag = "13")]
    pub requested_role: i32,
    /// Human-readable sender display name (shown on physical screen popups/annotations to prevent phishing).
    #[prost(string, tag = "14")]
    pub sender_name: String,
    /// Viewer supports 48kHz stereo Opus (`0x20`) + XOR-FEC (`0x28`) desktop audio (~96 kbps vs 387 kbps ADPCM).
    #[prost(bool, tag = "15")]
    pub supports_opus_audio: bool,
    /// S1 unified capability negotiation (codec flags, bulk capabilities, final_frame_ack, requested preset).
    #[prost(message, optional, tag = "16")]
    pub capabilities: Option<NegotiatedCapabilities>,
    /// Explicit same-account takeover request: atomically kicks the current controller (zero concurrent encoders).
    #[prost(bool, tag = "17")]
    pub force_takeover: bool,
    /// True when the viewer's active transport is 4G/5G cellular (Android TRANSPORT_CELLULAR / iOS NWPath cellular).
    #[prost(bool, tag = "18")]
    pub cellular_network: bool,
    /// Phase C (Node C2): Viewer supports `0x12` (`MEDIA_VIDEO_RLNC_V1`) cross-frame sliding-window RLNC.
    #[prost(bool, tag = "19")]
    pub supports_sliding_rlnc_v1: bool,
}

/// Reserved. Every field of a capture reconfiguration currently travels as an
/// `Unspecified` `HostCommand` with a `quality:` argument; this typed message was never
/// wired up. Keep the tag allocated so a future typed migration cannot collide.
#[derive(Clone, PartialEq, Message)]
pub struct CaptureConfig {
    #[prost(enumeration = "VideoCodec", tag = "1")]
    pub codec: i32,
    #[prost(enumeration = "ChromaFormat", tag = "2")]
    pub chroma: i32,
    #[prost(uint32, tag = "3")]
    pub fps: u32,
    #[prost(uint32, tag = "4")]
    pub max_bitrate_kbps: u32,
    #[prost(uint32, tag = "5")]
    pub width: u32,
    #[prost(uint32, tag = "6")]
    pub height: u32,
    #[prost(uint32, tag = "7")]
    pub display_index: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct KeyEvent {
    #[prost(uint32, tag = "1")]
    pub vk_code: u32,
    #[prost(uint32, tag = "2")]
    pub scan_code: u32,
    #[prost(bool, tag = "3")]
    pub pressed: bool,
    /// Win32 extended-key flag (`(lParam >> 24) & 1`) for exact Right-Alt / Right-Ctrl / Nav-cluster typing.
    #[prost(bool, tag = "4")]
    pub extended: bool,
    /// Monotonic input sequence shared with `0x27` 0-RTT companion datagrams (0 = legacy/unsequenced).
    #[prost(uint32, tag = "5")]
    pub input_seq: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct MouseMoveAbs {
    #[prost(float, tag = "1")]
    pub x: f32,
    #[prost(float, tag = "2")]
    pub y: f32,
    /// Optional monotonic sequence shared with `FastMouseDatagram` (0 = legacy/unsequenced).
    #[prost(uint32, tag = "3")]
    pub seq: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct MouseMoveRel {
    #[prost(int32, tag = "1")]
    pub dx: i32,
    #[prost(int32, tag = "2")]
    pub dy: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct MouseButton {
    #[prost(uint32, tag = "1")]
    pub button: u32,
    #[prost(bool, tag = "2")]
    pub pressed: bool,
    /// Monotonic input sequence shared with `0x27` 0-RTT companion datagrams (0 = legacy/unsequenced).
    #[prost(uint32, tag = "3")]
    pub input_seq: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct MouseWheel {
    #[prost(int32, tag = "1")]
    pub dx: i32,
    #[prost(int32, tag = "2")]
    pub dy: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct TextInput {
    #[prost(string, tag = "1")]
    pub content: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct GamepadState {
    #[prost(uint32, tag = "1")]
    pub slot: u32,
    #[prost(uint32, tag = "2")]
    pub buttons: u32,
    #[prost(uint32, tag = "3")]
    pub left_trigger: u32,
    #[prost(uint32, tag = "4")]
    pub right_trigger: u32,
    #[prost(int32, tag = "5")]
    pub left_x: i32,
    #[prost(int32, tag = "6")]
    pub left_y: i32,
    #[prost(int32, tag = "7")]
    pub right_x: i32,
    #[prost(int32, tag = "8")]
    pub right_y: i32,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum InputKind {
    #[prost(message, tag = "1")]
    Key(KeyEvent),
    #[prost(message, tag = "2")]
    MouseAbs(MouseMoveAbs),
    #[prost(message, tag = "3")]
    MouseRel(MouseMoveRel),
    #[prost(message, tag = "4")]
    MouseButton(MouseButton),
    #[prost(message, tag = "5")]
    MouseWheel(MouseWheel),
    #[prost(message, tag = "6")]
    TextInput(TextInput),
    #[prost(message, tag = "7")]
    Gamepad(GamepadState),
}

#[derive(Clone, PartialEq, Message)]
pub struct InputEvent {
    #[prost(oneof = "InputKind", tags = "1, 2, 3, 4, 5, 6, 7")]
    pub event: Option<InputKind>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GamepadRumble {
    #[prost(uint32, tag = "1")]
    pub slot: u32,
    #[prost(uint32, tag = "2")]
    pub left_motor: u32,
    #[prost(uint32, tag = "3")]
    pub right_motor: u32,
}

/// Canonical standard cursor shape IDs shared across Windows Host (`cursor.rs`),
/// Windows Viewer (`hw_cursor.rs` / `window.rs`), and cross-platform clients (macOS/iOS/Android).
pub mod standard_cursor {
    pub const ARROW: u64 = 0;
    pub const IBEAM: u64 = 1;
    pub const HAND: u64 = 2;
    pub const WAIT: u64 = 3;
    pub const CROSS: u64 = 4;
    pub const SIZENS: u64 = 5;
    pub const SIZEWE: u64 = 6;
    pub const SIZENWSE: u64 = 7;
    pub const SIZENESW: u64 = 8;
    pub const SIZEALL: u64 = 9;
    pub const NO: u64 = 10;
    pub const APPSTARTING: u64 = 11;
    pub const CUSTOM: u64 = 12;
}

#[derive(Clone, PartialEq, Message)]
pub struct CursorShape {
    #[prost(uint64, tag = "1")]
    pub shape_id: u64,
    #[prost(uint32, tag = "2")]
    pub width: u32,
    #[prost(uint32, tag = "3")]
    pub height: u32,
    #[prost(int32, tag = "4")]
    pub hot_x: i32,
    #[prost(int32, tag = "5")]
    pub hot_y: i32,
    #[prost(bool, tag = "6")]
    pub visible: bool,
    #[prost(bytes = "vec", tag = "7")]
    pub rgba_or_png: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct TelemetryFeedback {
    #[prost(uint64, tag = "1")]
    pub ts_ms: u64,
    #[prost(uint32, tag = "2")]
    pub received_packets: u32,
    #[prost(uint32, tag = "3")]
    pub lost_packets: u32,
    #[prost(uint32, tag = "4")]
    pub fec_recovered_packets: u32,
    #[prost(float, tag = "5")]
    pub loss_percent: f32,
    #[prost(float, tag = "6")]
    pub rtt_ms: f32,
    #[prost(float, tag = "7")]
    pub jitter_ms: f32,
    #[prost(uint32, tag = "8")]
    pub rendered_fps: u32,
    /// v2.2 10us-resolution segmented pipeline latency P50/P99 (milliseconds).
    #[prost(float, tag = "9")]
    pub cap_p50_ms: f32,
    #[prost(float, tag = "10")]
    pub cap_p99_ms: f32,
    #[prost(float, tag = "11")]
    pub enc_p50_ms: f32,
    #[prost(float, tag = "12")]
    pub enc_p99_ms: f32,
    #[prost(float, tag = "13")]
    pub net_fec_p50_ms: f32,
    #[prost(float, tag = "14")]
    pub net_fec_p99_ms: f32,
    #[prost(float, tag = "15")]
    pub dec_p50_ms: f32,
    #[prost(float, tag = "16")]
    pub dec_p99_ms: f32,
    #[prost(float, tag = "17")]
    pub present_p50_ms: f32,
    #[prost(float, tag = "18")]
    pub present_p99_ms: f32,
    /// v2.0 separated 3-domain telemetry: window-delta QUIC transport packet loss (%).
    #[prost(float, tag = "19")]
    pub transport_loss_percent: f32,
    /// v2.0 window FEC-unrecoverable frame ratio (%).
    #[prost(float, tag = "20")]
    pub fec_unrecoverable_percent: f32,
    /// v2.0 exact window FEC-unrecoverable frame count (for single-frame deadzone).
    #[prost(uint32, tag = "21")]
    pub fec_unrecoverable_frames: u32,
    /// v2.0 local decoder/render queue drop count (strictly isolated from network congestion).
    #[prost(uint32, tag = "22")]
    pub local_drop_frames: u32,
    /// v2.0 viewer presentation FPS (including static heartbeat).
    #[prost(uint32, tag = "23")]
    pub present_fps: u32,
    /// v2.0 window transport sent/observed packet count (sample confidence).
    #[prost(uint32, tag = "24")]
    pub transport_sent_packets: u32,
    /// v2.0 client thermal state (0=nominal, 1=fair, 2=serious, 3=critical).
    #[prost(uint32, tag = "25")]
    pub thermal_level: u32,
    /// v2.0 telemetry schema version (`TELEMETRY_SCHEMA_V2 = 2`).
    #[prost(uint32, tag = "26")]
    pub telemetry_schema_ver: u32,
    /// v2.3 C1: One-way delay gradient slope (ms/s, Kalman/asymmetric EWMA trend).
    #[prost(float, tag = "27")]
    pub one_way_delay_gradient_ms: f32,
    /// v2.3 C1: Filtered one-way queue delay above path baseline (ms).
    #[prost(float, tag = "28")]
    pub filtered_queue_delay_ms: f32,
    /// v2.3 C1: Actual telemetry feedback interval for this sample (ms).
    #[prost(uint32, tag = "29")]
    pub feedback_interval_ms: u32,
    /// v2.3 C1: Packets received during this feedback interval.
    #[prost(uint32, tag = "30")]
    pub rx_packets_delta: u32,
    /// v2.3 C1: Bytes received during this feedback interval.
    #[prost(uint64, tag = "31")]
    pub rx_bytes_delta: u64,
    // Additive fields. Zero rates without samples are unknown.
    #[prost(uint32, tag = "32")]
    pub rx_fps: u32,
    #[prost(uint32, tag = "33")]
    pub decoded_fps: u32,
    #[prost(uint32, tag = "34")]
    pub submitted_fps: u32,
    #[prost(uint32, tag = "35")]
    pub displayed_fps: u32,
    #[prost(uint32, tag = "36")]
    pub merged_outputs: u32,
    #[prost(uint32, tag = "37")]
    pub display_window_ms: u32,
    #[prost(float, tag = "38")]
    pub decode_p95_ms: f32,
    #[prost(uint64, tag = "39")]
    pub path_epoch: u64,
    #[prost(uint32, tag = "40")]
    pub confirmed_missing_shards: u32,
    #[prost(uint32, tag = "41")]
    pub dependency_drops: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct RequestIdr {
    #[prost(uint32, tag = "1")]
    pub last_received_frame_id: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct ClipboardSync {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(string, tag = "2")]
    pub text: String,
    #[prost(string, tag = "3")]
    pub source_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AuthChallenge {
    #[prost(bool, tag = "1")]
    pub required: bool,
    #[prost(bytes = "vec", tag = "2")]
    pub salt: Vec<u8>,
    #[prost(bytes = "vec", tag = "3")]
    pub nonce: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AuthResponse {
    #[prost(string, tag = "1")]
    pub proof_hex: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum HostActionKind {
    Unspecified = 0,
    LockWorkstation = 1,
    SetPrivacyScreen = 2,
    SetHostMute = 3,
    SendWol = 4,
    Reboot = 5,
    Shutdown = 6,
    TurnOffMonitor = 7,
    OpenTaskManager = 8,
    SetRestoreMuteOnExit = 9,
    SetLockOnExit = 10,
    SwitchDisplay = 11,
    SetResolution = 12,
    LaunchApp = 13,
    SetCursorVisible = 14,
    /// Release every held key and mouse button immediately (Viewer focus loss / escape hotkey).
    ReleaseAllInput = 15,
    /// Create a Qlink Virtual Super Display (`arg`: JSON or `WxH@Hz[:extend|solo]`).
    CreateVirtualDisplay = 16,
    /// Destroy a Qlink Virtual Super Display (`arg`: `monitor_uid` or `"all"`).
    DestroyVirtualDisplay = 17,
    /// Hot-reconfigure a virtual display's resolution/refresh/DPI/topology (`extend`|`solo`).
    ConfigureVirtualDisplay = 18,
    /// Wake Windows lock screen and unlock session with credential in `arg` (requires Winlogon/SYSTEM access when locked).
    UnlockSession = 19,
    /// Trigger Host to download & install the latest official release from GitHub Releases and restart cleanly.
    UpdateHost = 20,
}

#[derive(Clone, PartialEq, Message)]
pub struct HostCommand {
    #[prost(enumeration = "HostActionKind", tag = "1")]
    pub action: i32,
    #[prost(bool, tag = "2")]
    pub enabled: bool,
    #[prost(string, tag = "3")]
    pub arg: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct HostStatus {
    #[prost(bool, tag = "1")]
    pub auth_accepted: bool,
    #[prost(string, tag = "2")]
    pub auth_message: String,
    #[prost(bool, tag = "3")]
    pub privacy_screen_active: bool,
    #[prost(bool, tag = "4")]
    pub host_muted: bool,
    #[prost(bool, tag = "5")]
    pub gamepad_driver_ready: bool,
    #[prost(string, tag = "6")]
    pub displays_json: String,
    #[prost(uint32, tag = "7")]
    pub active_display: u32,
    #[prost(string, tag = "8")]
    pub capture_mode: String,
    #[prost(string, tag = "9")]
    pub codec_name: String,
    #[prost(uint32, tag = "10")]
    pub privacy_mode: u32,
    /// Capability negotiation: true when Host decodes 0x23 `FastMouseDatagram` + seq arbitration.
    #[prost(bool, tag = "11")]
    pub supports_fast_mouse: bool,
    /// Actual active stream parameters applied by the Host encoder (0 = unknown/legacy).
    #[prost(uint32, tag = "12")]
    pub active_fps: u32,
    #[prost(uint32, tag = "13")]
    pub active_bitrate_kbps: u32,
    #[prost(uint32, tag = "14")]
    pub active_width: u32,
    #[prost(uint32, tag = "15")]
    pub active_height: u32,
    #[prost(string, tag = "16")]
    pub encoder_name: String,
    #[prost(bool, tag = "17")]
    pub encoder_hw: bool,
    /// v2.2 protocol & capability advertisement (0/1 = legacy, 2 = v2.2).
    #[prost(uint32, tag = "18")]
    pub protocol_version: u32,
    /// Host supports hardware cursor omission (DXGI or gated WGC `SetIsCursorCaptureEnabled(false)`).
    #[prost(bool, tag = "19")]
    pub supports_hw_cursor_passthrough: bool,
    /// Host supports dedicated high-priority Bi-Stream 2 (+10) & ordered 0-RTT fast input (`0x25..0x27`).
    #[prost(bool, tag = "20")]
    pub supports_fast_input_v2: bool,
    /// True when Host is currently omitting cursor from the active video stream (`FLAG_CURSOR_OMITTED`).
    #[prost(bool, tag = "21")]
    pub hw_cursor_omitted_active: bool,
    /// Authoritative session role assigned by Host (`1 = Controller`, `2 = Viewer`).
    #[prost(enumeration = "SessionRole", tag = "22")]
    pub assigned_role: i32,
    /// Device ID of the current sole active Controller on this Host.
    #[prost(string, tag = "23")]
    pub active_controller_id: String,
    /// Total currently connected read-only Viewers on this Host.
    #[prost(uint32, tag = "24")]
    pub viewer_count: u32,
    /// Active privacy screen wallpaper preset ID (e.g. `"tech_grid"`, `"solid_black"`).
    #[prost(string, tag = "25")]
    pub privacy_wallpaper: String,
    /// S1 authoritative Host capability negotiation response (granted_caps_mask, grant_epoch, bulk, final_frame_ack).
    #[prost(message, optional, tag = "26")]
    pub capabilities: Option<NegotiatedCapabilities>,
    /// Qlink Virtual Super Display status (`"not_installed"` | `"ready"` | `"active"` | `"error"`).
    #[prost(string, tag = "27")]
    pub vdd_status: String,
    /// Active virtual display backend (`"qlink-idd"` | `"parsec-vdd"` | `"mtt-vdd"` | `"none"`).
    #[prost(string, tag = "28")]
    pub vdd_backend: String,
    /// True when Solo Virtual Display (Hardware Privacy Mode) is currently active on the Host.
    #[prost(bool, tag = "29")]
    pub vdd_solo_active: bool,
    /// True when the Host Windows session is currently on the Lock Screen (`Winlogon` / WTS locked).
    #[prost(bool, tag = "30")]
    pub session_locked: bool,
    /// Capability negotiation: true when Host handles `SwitchPath(route_kind >= 3)` explicit Relay
    /// rollback (defaults to `false` for `<= v2.2.9` Hosts where `route_kind >= 3` falls through to Direct IPv4).
    #[prost(bool, tag = "31")]
    pub supports_relay_rollback: bool,
    /// Host application version string (e.g. `"2.3.1"`), empty for legacy `<= v2.3.0` Hosts.
    #[prost(string, tag = "32")]
    pub host_app_version: String,
    /// Host OS platform (`"windows"` | `"macos"` | `"ios"` | `"android"`).
    #[prost(string, tag = "33")]
    pub host_os_platform: String,
    /// True when the Windows Host is running elevated as `LOCAL SYSTEM` (`QlinkHostService`).
    #[prost(bool, tag = "34")]
    pub host_running_as_system: bool,
    /// Optional structured result from the previous remote self-update (`last-update-result.json`).
    #[prost(string, tag = "35")]
    pub last_update_result: String,
    /// Non-empty when desktop capture is blocked (e.g. `"winlogon_requires_service"`).
    #[prost(string, tag = "36")]
    pub capture_blocked_reason: String,
}

/// Authoritative per-session role enforced at the Host protocol layer (`INP-15`, `INP-16`, `VIEW-01..12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum SessionRole {
    Unspecified = 0,
    /// Full control (sole active controller per Host at any instant).
    Controller = 1,
    /// Read-only viewer: strictly whitelisted to Annotation, File Download, Voice Chat, and Message Popup.
    Viewer = 2,
}

/// Viewer/Controller request to claim or voluntarily release Host control (`INP-15`, `VIEW-06`, `VIEW-07`).
#[derive(Clone, PartialEq, Message)]
pub struct ControlRoleRequest {
    /// True to request/claim exclusive Controller role (preempts current controller if authorized).
    #[prost(bool, tag = "1")]
    pub claim: bool,
    /// True to voluntarily step down from Controller to read-only Viewer.
    #[prost(bool, tag = "2")]
    pub release: bool,
    /// Optional Hub-issued or Host-issued lease token / authorization proof.
    #[prost(string, tag = "3")]
    pub lease_token: String,
    /// Monotonic lease epoch expected by caller (prevents stale replay attacks, `VIEW-07`).
    #[prost(uint64, tag = "4")]
    pub expected_epoch: u64,
}

/// Host authoritative notification whenever a session's role or the active controller changes.
#[derive(Clone, PartialEq, Message)]
pub struct ControlRoleUpdate {
    #[prost(enumeration = "SessionRole", tag = "1")]
    pub role: i32,
    #[prost(string, tag = "2")]
    pub controller_device_id: String,
    #[prost(string, tag = "3")]
    pub controller_name: String,
    #[prost(uint32, tag = "4")]
    pub viewer_count: u32,
    #[prost(uint64, tag = "5")]
    pub lease_epoch: u64,
    #[prost(string, tag = "6")]
    pub reason: String,
    /// S1 authoritative 16-bit granted capability mask after this role update.
    #[prost(uint32, tag = "7")]
    pub granted_caps_mask: u32,
    /// S1 monotonic capability grant epoch.
    #[prost(uint64, tag = "8")]
    pub grant_epoch: u64,
}

/// Operation kind for Host physical-screen annotation overlays (`VIEW-01`, `VIEW-02`, `VIEW-08..12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum AnnotationOp {
    Unspecified = 0,
    /// Draw/append a polyline stroke in normalized `[0.0, 1.0]` monitor coordinates.
    Stroke = 1,
    /// Undo the sender's most recent stroke.
    Undo = 2,
    /// Clear all strokes belonging to this sender.
    ClearSender = 3,
    /// Clear all strokes from all participants on the display.
    ClearAll = 4,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct AnnotationPoint {
    /// Normalized `[0.0, 1.0]` horizontal coordinate on the target display.
    #[prost(float, tag = "1")]
    pub x: f32,
    /// Normalized `[0.0, 1.0]` vertical coordinate on the target display.
    #[prost(float, tag = "2")]
    pub y: f32,
}

/// Physical-screen annotation stroke/command sent by Controller or Viewer and rendered on Host's real monitor!
#[derive(Clone, PartialEq, Message)]
pub struct AnnotationEvent {
    #[prost(string, tag = "1")]
    pub sender_id: String,
    #[prost(string, tag = "2")]
    pub sender_name: String,
    #[prost(uint32, tag = "3")]
    pub display_index: u32,
    #[prost(enumeration = "AnnotationOp", tag = "4")]
    pub op: i32,
    #[prost(uint64, tag = "5")]
    pub stroke_id: u64,
    /// ARGB8888 stroke color (e.g. `0xFFFF3B30`).
    #[prost(uint32, tag = "6")]
    pub color_argb: u32,
    /// Stroke thickness in logical pixels (`1.0..=24.0`).
    #[prost(float, tag = "7")]
    pub thickness: f32,
    #[prost(message, repeated, tag = "8")]
    pub points: Vec<AnnotationPoint>,
    /// Auto-fade TTL in milliseconds (0 = persistent until cleared or session ends).
    #[prost(uint32, tag = "9")]
    pub ttl_ms: u32,
}

/// Physical-screen message popup sent by Viewer/Controller (`VIEW-05`, `VIEW-08..12`).
/// Rendered as plain text with sender identity (anti-phishing), non-focus-stealing, rate-limited,
/// and privacy-screen deferred up to 60s!
#[derive(Clone, PartialEq, Message)]
pub struct MessagePopup {
    #[prost(string, tag = "1")]
    pub sender_id: String,
    #[prost(string, tag = "2")]
    pub sender_name: String,
    #[prost(uint64, tag = "3")]
    pub message_id: u64,
    #[prost(string, tag = "4")]
    pub text: String,
    #[prost(uint32, tag = "5")]
    pub display_index: u32,
    #[prost(uint64, tag = "6")]
    pub sent_unix_ms: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct MessagePopupAck {
    #[prost(uint64, tag = "1")]
    pub message_id: u64,
    #[prost(bool, tag = "2")]
    pub displayed: bool,
    /// True when held in the 60s deferred queue because Host privacy screen is active (`VIEW-11`).
    #[prost(bool, tag = "3")]
    pub deferred_privacy: bool,
    #[prost(string, tag = "4")]
    pub reason: String,
}

/// Phase 2.2: Coordinates seamless Relay <-> P2P physical path promotion on an existing QUIC session.
#[derive(Clone, PartialEq, Message)]
pub struct SwitchPath {
    #[prost(uint64, tag = "1")]
    pub epoch: u64,
    /// 0 = Lan, 1 = Direct, 2 = P2p, 3 = RelayUdp, 4 = RelayWs, 5 = RelayMasque
    #[prost(uint32, tag = "2")]
    pub route_kind: u32,
    #[prost(string, tag = "3")]
    pub peer_addr: String,
    /// Dual-send overlap window in milliseconds (default 200ms).
    #[prost(uint32, tag = "4")]
    pub overlap_ms: u32,
}

/// S1 coarse UI capability presets mapped to exact 16-bit capability bitmasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum CapabilityPreset {
    Unspecified = 0,
    ViewOnly = 1,
    FileOnly = 2,
    Support = 3,
    Full = 4,
}

/// Bulk transport & tool-routing capabilities advertised during S1 unified negotiation.
#[derive(Clone, Copy, PartialEq, Eq, Message)]
pub struct BulkCapabilities {
    #[prost(bool, tag = "1")]
    pub bulk_alpn_v2: bool,
    #[prost(bool, tag = "2")]
    pub file_resume_v1: bool,
    #[prost(bool, tag = "3")]
    pub port_forward_routing: bool,
    #[prost(bool, tag = "4")]
    pub bulk_follow_migration: bool,
}

/// S1 unified versioned capability negotiation payload embedded in `Hello` and `HostStatus`.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct NegotiatedCapabilities {
    /// 0 = legacy, 3 = S1 unified capability negotiation.
    #[prost(uint32, tag = "1")]
    pub protocol_ver: u32,
    /// Both sides must set true to allow deep static VFR with final-frame ACK (`v3.1 #5`).
    #[prost(bool, tag = "2")]
    pub supports_final_frame_ack: bool,
    /// Bulk channel capabilities (`qlink-file/2`, resume, routing, migration follow).
    #[prost(message, optional, tag = "3")]
    pub bulk: Option<BulkCapabilities>,
    /// Client requested preset (Host may only narrow, never widen beyond local policy).
    #[prost(enumeration = "CapabilityPreset", tag = "4")]
    pub requested_preset: i32,
    /// Host authoritative 16-bit granted capability bitmask (`CAP_*` bits 0..=15).
    #[prost(uint32, tag = "5")]
    pub granted_caps_mask: u32,
    /// Host monotonic capability grant epoch (increments on every permission change).
    #[prost(uint64, tag = "6")]
    pub grant_epoch: u64,
    /// Client declares hardware low-latency decode support.
    #[prost(bool, tag = "7")]
    pub hw_low_latency_decode: bool,
}

/// Runtime codec downgrade notification (e.g. HEVC -> H.264 on decoder error or first-IDR timeout).
#[derive(Clone, PartialEq, Eq, Message)]
pub struct CodecFallback {
    #[prost(enumeration = "VideoCodec", tag = "1")]
    pub from_codec: i32,
    #[prost(enumeration = "VideoCodec", tag = "2")]
    pub to_codec: i32,
    #[prost(string, tag = "3")]
    pub reason: String,
}

/// v2.0 strongly-typed user quality intent (replaces legacy `quality:` string parsing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum QualityIntentMode {
    Auto = 0,
    OfficeText = 1,
    Gaming = 2,
    PowerSave = 3,
}

/// v2.0 strongly-typed quality intent sent from Viewer to Host EncodeSQC.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct QualityIntent {
    #[prost(enumeration = "QualityIntentMode", tag = "1")]
    pub mode: i32,
    /// 0 = keep current / auto ceiling.
    #[prost(uint32, tag = "2")]
    pub max_fps: u32,
    /// 0 = auto (SQC-driven); >0 = explicit manual bitrate cap in kbps.
    #[prost(uint32, tag = "3")]
    pub manual_bitrate_kbps: u32,
    /// Opt-in true-color HEVC 4:4:4 when both endpoints support hardware 4:4:4.
    #[prost(bool, tag = "4")]
    pub allow_444: bool,
    /// 0 = auto bpp scaling; 25..=100 = explicit manual scale percentage.
    #[prost(uint32, tag = "5")]
    pub manual_scale_pct: u32,
}

/// v2.0 Ed25519-authenticated binding sent as first message on `qlink-bulk/2` QUIC connection.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct BindBulk {
    #[prost(string, tag = "1")]
    pub session_id: String,
    #[prost(uint64, tag = "2")]
    pub ts_ms: u64,
    #[prost(bytes = "vec", tag = "3")]
    pub nonce: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    pub ed25519_sig: Vec<u8>,
}

/// Host-authoritative mid-session capability grant update / incremental revocation notification.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct CapabilityGrantUpdate {
    #[prost(uint32, tag = "1")]
    pub granted_caps_mask: u32,
    #[prost(uint64, tag = "2")]
    pub grant_epoch: u64,
    #[prost(enumeration = "CapabilityPreset", tag = "3")]
    pub active_preset: i32,
    #[prost(string, tag = "4")]
    pub reason: String,
}

/// v3.0+ coordinated background P2P punch trigger sent over an active Relay QUIC control stream.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct PunchSync {
    #[prost(uint64, tag = "1")]
    pub round_id: u64,
    #[prost(bool, tag = "2")]
    pub allow_birthday: bool,
    /// Fresh `"ip:port"` candidates discovered after initial connect (optional).
    #[prost(string, repeated, tag = "3")]
    pub fresh_addrs: Vec<String>,
    /// Sender's classified NAT type hint (`NatType::to_hint()`).
    #[prost(uint32, tag = "4")]
    pub sender_nat_hint: u32,
    /// Explicit complementary BirthdayRole requested for the receiver (`0=Auto, 1=HardOpener, 2=EasySprayer, 3=DualStride`).
    #[prost(uint32, tag = "5")]
    pub peer_birthday_role: u32,
    /// Shared deterministic RNG seed for non-overlapping birthday spray.
    #[prost(uint64, tag = "6")]
    pub round_seed: u64,
}

/// M3 mid-session incremental candidate update pushed over the surviving QUIC control stream
/// after an OS network interface change (`netmon`) or port-mapping lease renewal change.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct CandidateUpdate {
    #[prost(string, repeated, tag = "1")]
    pub addrs: Vec<String>,
    #[prost(uint32, tag = "2")]
    pub nat_hint: u32,
    #[prost(bool, tag = "3")]
    pub network_changed: bool,
    /// Monotonic sender network generation (`0` = legacy peer without generation tagging).
    #[prost(uint64, tag = "4")]
    pub generation: u64,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum ControlPayload {
    #[prost(message, tag = "10")]
    Hello(Hello),
    #[prost(message, tag = "11")]
    CaptureConfig(CaptureConfig),
    #[prost(message, tag = "12")]
    Input(InputEvent),
    #[prost(message, tag = "13")]
    Rumble(GamepadRumble),
    #[prost(message, tag = "14")]
    Cursor(CursorShape),
    #[prost(message, tag = "15")]
    Telemetry(TelemetryFeedback),
    #[prost(message, tag = "16")]
    RequestIdr(RequestIdr),
    #[prost(message, tag = "17")]
    Clipboard(ClipboardSync),
    #[prost(message, tag = "18")]
    AuthChallenge(AuthChallenge),
    #[prost(message, tag = "19")]
    AuthResponse(AuthResponse),
    #[prost(message, tag = "20")]
    HostCommand(HostCommand),
    #[prost(message, tag = "21")]
    HostStatus(HostStatus),
    #[prost(message, tag = "22")]
    SwitchPath(SwitchPath),
    #[prost(message, tag = "23")]
    RoleRequest(ControlRoleRequest),
    #[prost(message, tag = "24")]
    RoleUpdate(ControlRoleUpdate),
    #[prost(message, tag = "25")]
    Annotation(AnnotationEvent),
    #[prost(message, tag = "26")]
    Popup(MessagePopup),
    #[prost(message, tag = "27")]
    PopupAck(MessagePopupAck),
    #[prost(message, tag = "28")]
    CodecFallback(CodecFallback),
    #[prost(message, tag = "29")]
    CapabilityGrantUpdate(CapabilityGrantUpdate),
    #[prost(message, tag = "30")]
    QualityIntent(QualityIntent),
    #[prost(message, tag = "31")]
    BindBulk(BindBulk),
    #[prost(message, tag = "32")]
    PunchSync(PunchSync),
    #[prost(message, tag = "33")]
    CandidateUpdate(CandidateUpdate),
}

#[derive(Clone, PartialEq, Message)]
pub struct ControlMessage {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub ts_ms: u64,
    #[prost(oneof = "ControlPayload", tags = "10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33")]
    pub payload: Option<ControlPayload>,
}

/// Length-prefixed framing for QUIC streams (4-byte u32 BE length + protobuf payload).
pub fn frame_encode<M: Message>(msg: &M) -> Vec<u8> {
    let len = msg.encoded_len();
    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&(len as u32).to_be_bytes());
    msg.encode(&mut buf).expect("Vec encode cannot fail");
    buf
}
