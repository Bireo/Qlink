#ifndef QLINK_MOBILE_H
#define QLINK_MOBILE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct QlinkClient QlinkClient;

/* Connection state codes passed to `on_state` */
#define QLINK_STATE_CONNECTING   0
#define QLINK_STATE_CONNECTED    1
#define QLINK_STATE_DISCONNECTED 2
#define QLINK_STATE_ERROR        3
/* Stage text only; no session/media reset. */
#define QLINK_STATE_CONNECTING_PROGRESS 4

/* Route codes passed to `on_telemetry` */
#define QLINK_ROUTE_LAN_DIRECT   0
#define QLINK_ROUTE_IPV6_DIRECT  1
#define QLINK_ROUTE_IPV4_P2P     2
#define QLINK_ROUTE_RELAY_BACKUP 3

typedef void (*QlinkOnStateFn)(
    void *user_data,
    int32_t state_code,
    const char *route_utf8,
    const char *detail_utf8
);

typedef void (*QlinkOnVideoFrameFn)(
    void *user_data,
    uint8_t codec,
    bool keyframe,
    uint32_t frame_id,
    uint32_t rtp_ts_90k,
    const uint8_t *data,
    size_t len
);

typedef void (*QlinkOnAudioPcmFn)(
    void *user_data,
    uint32_t sample_rate,
    uint16_t channels,
    const int16_t *pcm,
    size_t sample_count
);

typedef void (*QlinkOnTelemetryFn)(
    void *user_data,
    float rtt_ms,
    float fps,
    float kbps,
    uint32_t fec_recovered,
    int32_t route_code
);

/* Unified extensible JSON event callback: telemetry_ex, host_status, clipboard, rumble, pty_output/exit/error */
typedef void (*QlinkOnEventJsonFn)(
    void *user_data,
    const char *event_json_utf8
);

typedef struct QlinkCallbacks {
    void *user_data;
    QlinkOnStateFn on_state;
    QlinkOnVideoFrameFn on_video_frame;
    QlinkOnAudioPcmFn on_audio_pcm;
    QlinkOnTelemetryFn on_telemetry;
} QlinkCallbacks;

/* Creates a Qlink mobile client, loading or generating its permanent Ed25519 identity at `identity_path_utf8` (NULL = ephemeral). */
QlinkClient *qlink_client_create(const char *identity_path_utf8);

/* Registers or clears (pass NULL cb) the extended JSON event listener on `client`. */
void qlink_client_set_event_callback(
    QlinkClient *client,
    void *user_data,
    QlinkOnEventJsonFn cb
);

/* Writes the permanent Device ID (e.g. "QL-XXXX-XXXX-XXXX-XXXX") into `out_buf`. Returns byte length or -1. */
int32_t qlink_client_device_id(const QlinkClient *client, char *out_buf, size_t out_cap);

/* Signs SEC-03 Ed25519 Proof-of-Possession JSON (`public_key_hex`, `bind_timestamp`, `bind_signature_hex`) for `/api/devices/bind`. */
int32_t qlink_client_sign_bind_pop(
    const QlinkClient *client,
    const char *account_id_utf8,
    char *out_json_buf,
    size_t out_cap
);

/* Pre-supplies or clears (NULL/empty) the remote assistance code for upcoming or active connections. */
void qlink_client_set_assist_code(QlinkClient *client, const char *code_utf8);

/* Configures whether pure server relay fallback and force-relay are permitted (default: false). */
void qlink_client_set_allow_pure_relay(QlinkClient *client, bool allow);

/* Controls whether Hub-signed Cloudflare Workers edge relay is allowed when direct P2P fails or force_relay is requested (default: false). */
void qlink_client_set_allow_cf_relay(QlinkClient *client, bool allow);

/* Reports whether the device is currently on a 4G/5G cellular link (for accurate Host 5G tuning). */
void qlink_client_set_cellular_network(QlinkClient *client, bool is_cellular);

/* Arms a one-shot same-account takeover flag sent in the next Hello handshake. */
void qlink_client_set_force_takeover(QlinkClient *client, bool enable);

/* Sets the human-readable device name sent in Hello.sender_name. */
void qlink_client_set_sender_name(QlinkClient *client, const char *name_utf8);

/* Submits an assistance code interactively in response to an `auth_challenge` JSON event. Returns 0 if sent immediately. */
int32_t qlink_client_submit_assist_code(QlinkClient *client, const char *code_utf8);
/* Submit only the code for the original auth_challenge event. 1 = stale/no pending. */
int32_t qlink_client_submit_assist_code_for_transport(
    QlinkClient *client, const char *code_utf8,
    uint64_t connection_epoch, uint64_t transport_attempt, uint64_t challenge_generation
);

/* Connects asynchronously to `target_device_id` via `hub_ws_url` using Free-First 4-Tier routing. Returns 0 on launch. */
/* Monotonic desktop request generation; 0 before first request. */
uint64_t qlink_client_connection_epoch(QlinkClient *client);
/* Active transport attempt for this original connection epoch; 0 if stale/not ready. */
uint64_t qlink_client_transport_attempt(QlinkClient *client, uint64_t connection_epoch);

int32_t qlink_client_connect(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *stun_addr_opt,
    bool force_relay,
    QlinkCallbacks callbacks
);

/* Extended connect separating strict Forced Relay (`force_relay`) from Relay-Assisted P2P (`relay_assist`). */
int32_t qlink_client_connect_ex(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *stun_addr_opt,
    bool force_relay,
    bool relay_assist,
    QlinkCallbacks callbacks
);

/* High-priority remote input injection APIs (non-blocking, safe from UI thread) */
void qlink_client_send_mouse_abs(QlinkClient *client, float x, float y);
void qlink_client_send_mouse_rel(QlinkClient *client, int32_t dx, int32_t dy);
void qlink_client_send_mouse_button(QlinkClient *client, uint32_t button, bool pressed);
void qlink_client_send_pen_sample(QlinkClient *client, float x, float y);
void qlink_client_send_mouse_button_at(QlinkClient *client, float x, float y, uint32_t button, bool pressed);
void qlink_client_send_mouse_wheel(QlinkClient *client, int32_t dx, int32_t dy);
void qlink_client_send_touch_frame(
    QlinkClient *client,
    size_t count,
    const uint32_t *pointer_ids,
    const uint8_t *phases,
    const float *xs,
    const float *ys
);
void qlink_client_set_video_paused(QlinkClient *client, bool paused);
void qlink_client_send_key(QlinkClient *client, uint32_t vk_code, uint32_t scan_code, bool pressed);
void qlink_client_send_text(QlinkClient *client, const char *utf8_text);
/* 1 queued, 0 unavailable, -1 exceeds the 128 KiB UTF-8 input limit. */
int32_t qlink_client_try_send_text(QlinkClient *client, const char *utf8_text);
void qlink_client_send_gamepad(
    QlinkClient *client,
    uint32_t slot,
    uint32_t buttons,
    uint32_t left_trigger,
    uint32_t right_trigger,
    int32_t left_x,
    int32_t left_y,
    int32_t right_x,
    int32_t right_y
);
void qlink_client_request_idr(QlinkClient *client);
/* Only for a foreground first-frame stall. A queued automatic fallback
   keeps the same user request, the remaining time, and relay restrictions. */
bool qlink_client_retry_startup_relay_for_transport(
    QlinkClient *client, uint64_t connection_epoch, uint64_t transport_attempt
);
void qlink_client_request_idr_for_transport(
    QlinkClient *client, uint64_t connection_epoch, uint64_t transport_attempt
);

/* Bidirectional clipboard & microphone PCM (48kHz stereo i16 -> IMA-ADPCM) */
void qlink_client_send_clipboard(QlinkClient *client, const char *utf8_text);
void qlink_client_send_mic_pcm(QlinkClient *client, const int16_t *pcm, size_t sample_count);
/* Scoped microphone PCM: 0 accepted by original transport, 1 stale/no lane, negative error. */
int32_t qlink_client_send_mic_pcm_for_transport(
    QlinkClient *client, const int16_t *pcm, size_t sample_count,
    uint64_t connection_epoch, uint64_t transport_attempt
);

/* Scoped microphone consent (each capture uses a positive monotonic generation). */
int32_t qlink_client_set_mic_generation_for_transport(
    QlinkClient *client, uint64_t connection_epoch, uint64_t transport_attempt,
    uint64_t mic_generation, bool enabled
);
int32_t qlink_client_send_mic_pcm_for_transport_generation(
    QlinkClient *client, const int16_t *pcm, size_t sample_count,
    uint64_t connection_epoch, uint64_t transport_attempt, uint64_t mic_generation
);

/* Host security/system/display actions */
#define QLINK_HOST_ACTION_QUALITY            0
#define QLINK_HOST_ACTION_LOCK               1
#define QLINK_HOST_ACTION_PRIVACY_SCREEN     2
#define QLINK_HOST_ACTION_MUTE_HOST          3
#define QLINK_HOST_ACTION_SEND_WOL           4
#define QLINK_HOST_ACTION_REBOOT             5
#define QLINK_HOST_ACTION_SHUTDOWN           6
#define QLINK_HOST_ACTION_TURN_OFF_MONITOR   7
#define QLINK_HOST_ACTION_OPEN_TASK_MANAGER  8
#define QLINK_HOST_ACTION_RESTORE_MUTE_EXIT  9
#define QLINK_HOST_ACTION_LOCK_ON_EXIT       10
#define QLINK_HOST_ACTION_SWITCH_DISPLAY     11
#define QLINK_HOST_ACTION_SET_RESOLUTION     12
#define QLINK_HOST_ACTION_LAUNCH_APP         13
#define QLINK_HOST_ACTION_SET_CURSOR_VISIBLE 14
#define QLINK_HOST_ACTION_RELEASE_ALL_INPUT  15
#define QLINK_HOST_ACTION_CREATE_VIRTUAL_DISPLAY    16
#define QLINK_HOST_ACTION_DESTROY_VIRTUAL_DISPLAY   17
#define QLINK_HOST_ACTION_CONFIGURE_VIRTUAL_DISPLAY 18
#define QLINK_HOST_ACTION_UNLOCK_SESSION            19
#define QLINK_HOST_ACTION_UPDATE_HOST               20
void qlink_client_send_host_command(QlinkClient *client, int32_t action, bool enabled, const char *arg_utf8);

/* Screen annotations (supported in Watch-Only & Controller modes; points_xy has point_count*2 floats in 0..1) */
void qlink_client_send_annotation_stroke(
    QlinkClient *client,
    uint64_t stroke_id,
    uint32_t color_argb,
    float thickness,
    const float *points_xy,
    size_t point_count
);
void qlink_client_clear_annotations(QlinkClient *client);

/* Frees a heap-allocated UTF-8 C string returned by dynamic-length Qlink FFI functions. */
void qlink_string_free(char *ptr);

/* Resumable BLAKE3-verified File Transfer over dedicated QUIC Bi-Stream (0x03). Call off UI thread. */
int32_t qlink_client_file_list(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *remote_path,
    bool force_relay,
    char *out_buf,
    size_t out_cap
);
/* Paginated remote directory listing returning a heap-allocated JSON string (free via `qlink_string_free`). */
char *qlink_client_list_dir_page(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *remote_path,
    uint32_t cursor,
    uint32_t limit,
    const char *query_utf8,
    bool force_relay
);
int64_t qlink_client_file_download(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *remote_path,
    const char *local_path,
    bool force_relay,
    char *err_buf,
    size_t err_cap
);
int64_t qlink_client_file_upload(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *local_path,
    const char *remote_path,
    bool force_relay,
    char *err_buf,
    size_t err_cap
);

/* Capture the full-account tools generation before scheduling asynchronous work.
 * Initial generation zero is valid; a NULL client returns UINT64_MAX.
 * Scoped APIs reject a stale caller rather than using the account at execution time. */
uint64_t qlink_client_tools_generation(QlinkClient *client);
int32_t qlink_client_file_list_for_tools_generation(
    QlinkClient *client, const char *hub_ws_url, const char *target_device_id,
    const char *remote_path, bool force_relay, char *out_buf, size_t out_cap,
    uint64_t tools_generation
);
char *qlink_client_list_dir_page_for_tools_generation(
    QlinkClient *client, const char *hub_ws_url, const char *target_device_id,
    const char *remote_path, uint32_t cursor, uint32_t limit,
    const char *query_utf8, bool force_relay, uint64_t tools_generation
);
int64_t qlink_client_file_download_for_tools_generation(
    QlinkClient *client, const char *hub_ws_url, const char *target_device_id,
    const char *remote_path, const char *local_path, bool force_relay,
    char *err_buf, size_t err_cap, uint64_t tools_generation
);
int64_t qlink_client_file_upload_for_tools_generation(
    QlinkClient *client, const char *hub_ws_url, const char *target_device_id,
    const char *local_path, const char *remote_path, bool force_relay,
    char *err_buf, size_t err_cap, uint64_t tools_generation
);
/* Cooperatively pauses any active file download/upload while flushing partial progress to disk. */
void qlink_client_file_pause(QlinkClient *client);
int32_t qlink_client_file_pause_for_tools_generation(QlinkClient *client, uint64_t tools_generation);

/* Starts/stops a lightweight pure-file P2P QUIC host strictly sandboxed to `file_root` (0 video/audio/input, 0 Aliyun file-body relay). */
int32_t qlink_client_enable_file_host(
    QlinkClient *client,
    const char *hub_url,
    const char *file_root,
    const char *stun_addr
);
void qlink_client_disable_file_host(QlinkClient *client);

/* Persistent ConPTY Remote Terminal over QUIC Bi-Stream (0x02). Output arrives via event JSON callback. */
int32_t qlink_client_pty_open(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *session_id,
    uint16_t cols,
    uint16_t rows,
    bool force_relay
);
/* Every resulting PTY event echoes request_ticket. Allocate increasing nonzero tickets
 * on each open/close before scheduling IO. Legacy zero is accepted only by legacy-only clients. */
int32_t qlink_client_pty_open_with_ticket(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    const char *session_id,
    uint16_t cols,
    uint16_t rows,
    bool force_relay,
    uint64_t request_ticket
);
int32_t qlink_client_pty_write(QlinkClient *client, const char *utf8_data);
int32_t qlink_client_pty_resize(QlinkClient *client, uint16_t cols, uint16_t rows);
/* Input and resize must carry the original open ticket, captured at user action time. */
int32_t qlink_client_pty_write_with_ticket(
    QlinkClient *client, const char *utf8_data, uint64_t request_ticket
);
int32_t qlink_client_pty_resize_with_ticket(
    QlinkClient *client, uint16_t cols, uint16_t rows, uint64_t request_ticket
);
void qlink_client_pty_close(QlinkClient *client);
/* Supply a newly allocated ticket; older/duplicate closes are no-ops. */
void qlink_client_pty_close_with_ticket(QlinkClient *client, uint64_t request_ticket);

/* Local TCP Port Forward over QUIC Bi-Stream (0x01). Returns bound local port (>0) or negative error. */
int32_t qlink_client_port_forward_start(
    QlinkClient *client,
    const char *hub_ws_url,
    const char *target_device_id,
    uint16_t local_port,
    const char *remote_host,
    uint16_t remote_port,
    bool force_relay,
    char *out_buf,
    size_t out_cap
);
int32_t qlink_client_port_forward_stop(QlinkClient *client, uint16_t local_port);
int32_t qlink_client_port_forward_start_for_tools_generation(
    QlinkClient *client, const char *hub_ws_url, const char *target_device_id,
    uint16_t local_port, const char *remote_host, uint16_t remote_port,
    bool force_relay, char *out_buf, size_t out_cap, uint64_t tools_generation
);
int32_t qlink_client_port_forward_stop_for_tools_generation(
    QlinkClient *client, uint16_t local_port, uint64_t tools_generation
);

/* v2.0 Video Codec bitmask flags for `qlink_client_set_video_caps` */
#define QLINK_CODEC_MASK_H264    (1u << 0)
#define QLINK_CODEC_MASK_HEVC    (1u << 1)

/* Configures hardware-probed mobile video decode capabilities & physical screen bounds before connect. */
void qlink_client_set_video_caps(
    QlinkClient *client,
    uint32_t codec_mask,
    uint32_t max_width,
    uint32_t max_height,
    uint32_t max_fps
);

/* Sends v2.0 strongly-typed Quality Intent (`0=Auto, 1=OfficeText, 2=Gaming, 3=PowerSave`). */
void qlink_client_set_quality_intent(
    QlinkClient *client,
    int32_t mode,
    uint32_t manual_bitrate_kbps,
    uint32_t max_fps,
    uint32_t manual_scale_pct,
    bool allow_444
);

/* Reports OS thermal severity (`0=Nominal, 1=Fair, 2=Serious, 3=Critical`) for adaptive power/FPS control. */
void qlink_client_report_thermal_state(QlinkClient *client, uint32_t thermal_level);

/* Selects mobile Audio DSP backend (`0=SubbandAec3, 1=NativeHardwarePassthrough`). */
void qlink_client_set_audio_dsp_mode(QlinkClient *client, uint32_t mode);

/* Full-lifecycle Dev Telemetry & Blackbox Diagnostics API (prod export + dev live monitor). */
int32_t qlink_client_init_dev_log(
    QlinkClient *client,
    const char *log_dir_utf8,
    const char *platform_utf8,
    bool is_dev
);
uint64_t qlink_client_log_event(
    QlinkClient *client,
    const char *level_utf8,
    const char *phase_utf8,
    const char *domain_utf8,
    const char *action_utf8,
    const char *outcome_utf8,
    uint64_t duration_ms,
    const char *trace_id_utf8,
    const char *data_json_utf8
);
uint64_t qlink_client_mark_anomaly(QlinkClient *client, const char *note_utf8);
int32_t qlink_client_poll_diag_events(
    QlinkClient *client,
    uint64_t since_seq,
    char *out_buf,
    size_t out_cap
);
void qlink_client_clear_diag_events(QlinkClient *client);
int32_t qlink_client_export_diagnostics(
    QlinkClient *client,
    const char *out_zip_path_utf8,
    bool slice_only
);

/* Built-in 10-stage Dev AutoTest Suite (zero manual bookmarking; full telemetry recorded). */
int32_t qlink_client_start_auto_test(QlinkClient *client);
void qlink_client_stop_auto_test(QlinkClient *client);
int32_t qlink_client_auto_test_status(
    QlinkClient *client,
    char *out_buf,
    size_t out_cap
);

/* Requests Host to downgrade active video codec (e.g. HEVC=2 -> H264=1) when hardware decode stalls. */
void qlink_client_request_codec_fallback(
    QlinkClient *client,
    uint8_t from_codec,
    uint8_t to_codec,
    const char *reason_utf8
);
void qlink_client_request_codec_fallback_for_transport(
    QlinkClient *client,
    uint8_t from_codec,
    uint8_t to_codec,
    const char *reason_utf8,
    uint64_t connection_epoch,
    uint64_t transport_attempt
);

/* Reports measured mobile hardware decode (`dec_ms`) and VSync/layer present (`present_ms`) latency. */
void qlink_client_record_output(QlinkClient *client, uint32_t event, uint64_t age_ns);
/* Scoped startup receipts (age_ns = 0): 5 opt in synchronously at CONNECTED,
   6 Android matched render/texture ready, 7 Apple layer submission.
   These events never increment rendered FPS. */
void qlink_client_record_output_for_transport(
    QlinkClient *client, uint32_t event, uint64_t age_ns,
    uint64_t connection_epoch, uint64_t transport_attempt
);
/* submit_ms measures the surface handoff. */
void qlink_client_record_decode_present(
    QlinkClient *client,
    float dec_ms,
    float submit_ms
);
void qlink_client_record_decode_present_for_transport(
    QlinkClient *client, float dec_ms, float submit_ms,
    uint64_t connection_epoch, uint64_t transport_attempt
);

/* Reports a local mobile decoder/displayLayer queue drop into 3-domain telemetry (`local_drop_frames`). */
void qlink_client_record_local_drop(
    QlinkClient *client,
    uint32_t count
);
void qlink_client_record_local_drop_for_transport(
    QlinkClient *client, uint32_t count, uint64_t connection_epoch, uint64_t transport_attempt
);

/* Notifies Rust `netmon` of an OS network interface/route change (Wi-Fi <-> 5G roaming). */
void qlink_client_notify_network_changed(void);

/* Disconnects the active session (keeps `QlinkClient` reusable). */
/* Desktop-only disconnect retires its bound tool grants, not independently authenticated tools.
 * Use full disconnect for explicit logout/dispose. */
void qlink_client_disconnect_desktop(QlinkClient *client);
void qlink_client_disconnect(QlinkClient *client);

/* Disconnects and frees all resources owned by `QlinkClient`. */
void qlink_client_destroy(QlinkClient *client);

/* ---- Network Diagnostics, Local NIC MAC Enumeration, WoL & Proxy Helpers ---- */

/* Runs standalone P2P/NAT diagnostics (STUN probe, LAN IPv4, IPv6, verdict) and writes JSON into `out_buf`. Returns byte length (>=0) or negative error code. */
int32_t qlink_net_run_diagnostics(
    const char *hub_ws_url,
    const char *stun_addr_opt,
    char *out_buf,
    size_t out_cap
);

/* Enumerates local network interfaces (`[{"name":"en0","mac":"...","ip":"...","ips":[...],"is_physical":true}]`) into `out_buf`. Returns byte length (>=0) or negative error code. */
int32_t qlink_net_get_local_macs(
    char *out_buf,
    size_t out_cap
);

/* Sends an IEEE 802.3 Wake-on-LAN Magic Packet (`broadcast_ip_opt` NULL/empty defaults to 255.255.255.255:9). Returns 0 on success or negative error code. */
int32_t qlink_net_send_wol(
    const char *mac_utf8,
    const char *broadcast_ip_opt,
    char *err_buf,
    size_t err_cap
);

/* Thread-safely sets or clears (NULL/empty) the process-wide `QLINK_PROXY_URL` ("http://..." or "socks5://..."). */
void qlink_net_set_proxy_url(const char *proxy_url_utf8);

/* Tests HTTP CONNECT or SOCKS5 proxy handshake latency & reachability to `target_ws_url_utf8`, writing JSON result to `out_buf`. Returns byte length (>=0) or negative error code. */
int32_t qlink_net_test_proxy(
    const char *proxy_url_utf8,
    const char *target_ws_url_utf8,
    char *out_buf,
    size_t out_cap
);

#ifdef __cplusplus
}
#endif

#endif /* QLINK_MOBILE_H */
