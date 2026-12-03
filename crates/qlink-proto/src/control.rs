use prost::Message;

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
}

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
}

/// Phase 2.2: Coordinates seamless Relay <-> P2P physical path promotion on an existing QUIC session.
#[derive(Clone, PartialEq, Message)]
pub struct SwitchPath {
    #[prost(uint64, tag = "1")]
    pub epoch: u64,
    /// 0 = Lan, 1 = Direct, 2 = P2p, 3 = RelayUdp, 4 = RelayWs
    #[prost(uint32, tag = "2")]
    pub route_kind: u32,
    #[prost(string, tag = "3")]
    pub peer_addr: String,
    /// Dual-send overlap window in milliseconds (default 200ms).
    #[prost(uint32, tag = "4")]
    pub overlap_ms: u32,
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
}

#[derive(Clone, PartialEq, Message)]
pub struct ControlMessage {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub ts_ms: u64,
    #[prost(oneof = "ControlPayload", tags = "10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22")]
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
