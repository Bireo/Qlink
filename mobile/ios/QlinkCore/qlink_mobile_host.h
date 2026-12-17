#ifndef QLINK_MOBILE_HOST_H
#define QLINK_MOBILE_HOST_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "qlink_mobile.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct QlinkHost QlinkHost;

/* Mobile Host state codes passed to `on_host_state` */
#define QLINK_HOST_STATE_STOPPED      0
#define QLINK_HOST_STATE_STARTING     1
#define QLINK_HOST_STATE_READY        2
#define QLINK_HOST_STATE_IN_SESSION   3
#define QLINK_HOST_STATE_ERROR        4

/* Mobile Host capability bitmask flags (matches `qlink_proto::mobile::MOBILE_CAP_*`) */
#define QLINK_MOBILE_CAP_TOUCH_INJECT        (1u << 0)
#define QLINK_MOBILE_CAP_MOBILE_NAV          (1u << 1)
#define QLINK_MOBILE_CAP_AUDIO_CAPTURE       (1u << 2)
#define QLINK_MOBILE_CAP_ANNOTATION_OVERLAY  (1u << 3)
#define QLINK_MOBILE_CAP_EXTERNAL_HID        (1u << 5)

/* Session role constants passed to `qlink_host_respond_request` */
#define QLINK_ROLE_CONTROLLER 1
#define QLINK_ROLE_VIEWER     2

/* Multi-touch action codes passed to `qlink_client_send_mobile_touch` */
#define QLINK_TOUCH_DOWN   0
#define QLINK_TOUCH_MOVE   1
#define QLINK_TOUCH_UP     2
#define QLINK_TOUCH_CANCEL 3

typedef void (*QlinkHostOnStateFn)(
    void *user_data,
    int32_t state_code,
    const char *detail_utf8
);

typedef void (*QlinkHostOnIncomingRequestFn)(
    void *user_data,
    const char *session_id_utf8,
    const char *viewer_name_utf8,
    const char *viewer_platform_utf8,
    bool same_account
);

typedef void (*QlinkHostOnSessionEventFn)(
    void *user_data,
    const char *event_json_utf8
);

typedef void (*QlinkHostOnTouchJsonFn)(
    void *user_data,
    const char *touch_json_utf8
);

typedef void (*QlinkHostOnTextInputFn)(
    void *user_data,
    const char *utf8_text
);

typedef void (*QlinkHostOnMobileActionFn)(
    void *user_data,
    const char *action_utf8,
    bool enabled
);

typedef void (*QlinkHostOnAnnotationJsonFn)(
    void *user_data,
    const char *annotation_json_utf8
);

typedef void (*QlinkHostOnClipboardFn)(
    void *user_data,
    const char *utf8_text
);

typedef void (*QlinkHostOnViewerAudioPcmFn)(
    void *user_data,
    uint32_t sample_rate,
    uint16_t channels,
    const int16_t *pcm,
    size_t sample_count
);

typedef void (*QlinkHostOnEncoderConfigFn)(
    void *user_data,
    uint32_t target_bitrate_kbps,
    uint32_t target_fps,
    bool request_idr
);

typedef struct QlinkHostCallbacks {
    void *user_data;
    QlinkHostOnStateFn on_host_state;
    QlinkHostOnIncomingRequestFn on_incoming_request;
    QlinkHostOnSessionEventFn on_session_event;
    QlinkHostOnTouchJsonFn on_touch_json;
    QlinkHostOnTextInputFn on_text_input;
    QlinkHostOnMobileActionFn on_mobile_action;
    QlinkHostOnAnnotationJsonFn on_annotation_json;
    QlinkHostOnClipboardFn on_clipboard;
    QlinkHostOnViewerAudioPcmFn on_viewer_audio_pcm;
    QlinkHostOnEncoderConfigFn on_encoder_config;
} QlinkHostCallbacks;

/* Creates a Qlink mobile Host sharing the device's permanent Ed25519 identity. */
QlinkHost *qlink_host_create(const char *identity_path_utf8, const char *platform_utf8);

/* Writes the permanent Device ID into `out_buf`. Returns byte length or -1. */
int32_t qlink_host_device_id(const QlinkHost *host, char *out_buf, size_t out_cap);

/* Sets or rotates the 6-digit assistance verification code required for non-same-account peers. */
void qlink_host_set_assist_code(QlinkHost *host, const char *code_utf8);

/* Controls whether verified same-account peers can connect without a manual popup (default: true). */
void qlink_host_set_same_account_auto_approve(QlinkHost *host, bool allow);

/* Starts registering online with `hub_ws_url` and accepting incoming mobile/desktop Viewers. */
int32_t qlink_host_start(
    QlinkHost *host,
    const char *hub_ws_url,
    const char *device_name_utf8,
    uint32_t capabilities_mask,
    QlinkHostCallbacks callbacks
);

/* Approves or rejects a pending `on_incoming_request` session with `QLINK_ROLE_CONTROLLER` or `QLINK_ROLE_VIEWER`. */
int32_t qlink_host_respond_request(
    QlinkHost *host,
    const char *session_id_utf8,
    bool accept,
    int32_t granted_role
);

/* Pushes an Annex-B H.264 (codec=1) or HEVC (codec=2) compressed frame from MediaCodec/VideoToolbox. */
int32_t qlink_host_push_video_nalu(
    QlinkHost *host,
    uint8_t codec,
    bool keyframe,
    uint32_t rtp_ts_90k,
    uint32_t rotation_deg,
    const uint8_t *data,
    size_t len
);

/* Pushes an Annex-B H.264/HEVC frame with segmented capture/encode telemetry (in 10us steps) and v2 flags. */
int32_t qlink_host_push_video_nalu_v2(
    QlinkHost *host,
    uint8_t codec,
    bool keyframe,
    uint32_t rtp_ts_90k,
    uint32_t rotation_deg,
    uint16_t cap_delta_10us,
    uint16_t enc_delta_10us,
    uint8_t extra_flags,
    const uint8_t *data,
    size_t len
);

/* Pushes 48kHz stereo i16 PCM captured from device audio playback / microphone. */
int32_t qlink_host_push_audio_pcm(
    QlinkHost *host,
    uint32_t sample_rate,
    uint16_t channels,
    const int16_t *pcm,
    size_t sample_count
);

/* Pushes updated clipboard text from the hosted mobile device to the active Viewer. */
void qlink_host_send_clipboard(QlinkHost *host, const char *utf8_text);

/* Updates live mobile Host metadata (resolution, rotation, privacy pause, FLAG_SECURE status, caps) and notifies Viewer. */
void qlink_host_update_status(
    QlinkHost *host,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    uint32_t rotation_deg,
    bool privacy_paused,
    bool secure_blocked,
    uint32_t capabilities_mask
);

/* Immediately terminates an active session (or all active sessions when `session_id_utf8` is NULL/empty). */
void qlink_host_kick_session(QlinkHost *host, const char *session_id_utf8);

/* Stops hosting and disconnects active sessions (keeps `QlinkHost` reusable). */
void qlink_host_stop(QlinkHost *host);

/* Stops hosting and frees all resources owned by `QlinkHost`. */
void qlink_host_destroy(QlinkHost *host);

/* ---- Desktop Host Extensions (macOS ScreenCaptureKit + VideoToolbox + CGEvent) ---- */

#define QLINK_DESKTOP_INPUT_MOUSE_ABS    1
#define QLINK_DESKTOP_INPUT_MOUSE_REL    2
#define QLINK_DESKTOP_INPUT_MOUSE_BUTTON 3
#define QLINK_DESKTOP_INPUT_MOUSE_WHEEL  4
#define QLINK_DESKTOP_INPUT_KEY          5
#define QLINK_DESKTOP_INPUT_HOST_CMD     6

typedef void (*QlinkHostOnDesktopInputFn)(
    void *user_data,
    int32_t kind,
    float f0,
    float f1,
    int32_t i0,
    int32_t i1,
    bool flag,
    const char *text_utf8
);

/* Registers (or clears when cb == NULL) the zero-allocation desktop input & host-command callback. */
void qlink_host_set_desktop_input_callback(
    QlinkHost *host,
    void *user_data,
    QlinkHostOnDesktopInputFn cb
);

/* Updates the JSON array of desktop displays and active display index advertised in HostStatus. */
void qlink_host_set_displays_json(
    QlinkHost *host,
    const char *displays_json_utf8,
    uint32_t active_display
);

/* Sets active video codec name advertised in HostStatus ("h264" or "hevc"). */
void qlink_host_set_codec_name(
    QlinkHost *host,
    const char *codec_utf8
);

/* Sets optional root directory sandbox for remote file browsing/transfer (NULL/empty = unrestricted). */
void qlink_host_set_file_root(
    QlinkHost *host,
    const char *root_path_utf8
);

/* Clipboard policy modes passed to `qlink_host_set_policy_flags` */
#define QLINK_CLIPBOARD_BIDIRECTIONAL 0
#define QLINK_CLIPBOARD_SEND_ONLY     1
#define QLINK_CLIPBOARD_RECEIVE_ONLY  2
#define QLINK_CLIPBOARD_DISABLED      3

/* Configures runtime Host security policies (remote assist, file transfer, clipboard direction). */
void qlink_host_set_policy_flags(
    QlinkHost *host,
    bool allow_remote_assist,
    bool allow_file_transfer,
    uint32_t clipboard_mode
);

/* ---- Viewer-side Mobile-to-Mobile Helpers (reuse existing QlinkClient handle) ---- */

/* Sends a normalized multi-touch event (up to 10 pointers) to a mobile Host. */
void qlink_client_send_mobile_touch(
    QlinkClient *client,
    uint8_t action,
    uint32_t action_index,
    uint32_t seq,
    const uint32_t *pointer_ids,
    const float *xs,
    const float *ys,
    const float *pressures,
    size_t pointer_count
);

/* Sends a mobile navigation/system command (e.g. "nav_back", "nav_home", "nav_recents", "notifications", "vol_up", "lock"). */
void qlink_client_send_mobile_action(
    QlinkClient *client,
    const char *action_name_utf8,
    bool enabled
);

#ifdef __cplusplus
}
#endif

#endif /* QLINK_MOBILE_HOST_H */
