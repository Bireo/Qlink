#include <jni.h>
#include <limits.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "qlink_mobile.h"

typedef struct {
    JavaVM *vm;
    jobject listener_global;
    jmethodID on_state_mid;
    jmethodID on_video_mid;
    jmethodID on_audio_mid;
    jmethodID on_telemetry_mid;
    jmethodID on_event_json_mid;
} AndroidCallbackCtx;

static pthread_once_t g_tls_once = PTHREAD_ONCE_INIT;
static pthread_key_t g_jni_detach_key;

static void detach_jni_thread(void *vm_ptr) {
    JavaVM *vm = (JavaVM *)vm_ptr;
    if (vm) {
        (*vm)->DetachCurrentThread(vm);
    }
}

static void init_jni_tls_key(void) {
    pthread_key_create(&g_jni_detach_key, detach_jni_thread);
}

/* Attaches a Rust Tokio worker thread to the JVM ONCE and auto-detaches on thread exit,
 * eliminating 110x/sec Attach/DetachCurrentThread stalls on Android! */
static JNIEnv *attach_env_cached(JavaVM *vm) {
    JNIEnv *env = NULL;
    if (!vm) return NULL;
    jint rc = (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6);
    if (rc == JNI_OK) {
        return env;
    }
    if (rc == JNI_EDETACHED) {
        pthread_once(&g_tls_once, init_jni_tls_key);
        if ((*vm)->AttachCurrentThread(vm, &env, NULL) == 0) {
            pthread_setspecific(g_jni_detach_key, vm);
            return env;
        }
    }
    return NULL;
}

static void clear_exception(JNIEnv *env) {
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionClear(env);
    }
}

/* Converts standard UTF-8 (including 4-byte supplementary Emoji >= U+10000) into UTF-16
 * and creates a Java String via NewString, avoiding ART CheckJNI aborts on NewStringUTF. */
static jstring new_jstring_from_utf8(JNIEnv *env, const char *utf8) {
    if (!env) return NULL;
    if (!utf8 || utf8[0] == '\0') {
        jstring empty = (*env)->NewString(env, (const jchar *)"", 0);
        if (!empty) clear_exception(env);
        return empty;
    }
    size_t byte_len = strlen(utf8);
    if (byte_len > (size_t)(INT_MAX / 2)) {
        byte_len = (size_t)(INT_MAX / 2);
    }
    /* Worst-case UTF-16 code units <= byte_len (ASCII=1:1, 2/3-byte=1 unit, 4-byte=2 units). */
    jchar stack_buf[512];
    jchar *u16 = stack_buf;
    if (byte_len > (sizeof(stack_buf) / sizeof(stack_buf[0]))) {
        u16 = (jchar *)malloc(byte_len * sizeof(jchar));
        if (!u16) return NULL;
    }
    size_t i = 0;
    jsize out_len = 0;
    const unsigned char *s = (const unsigned char *)utf8;
    while (i < byte_len) {
        unsigned char b0 = s[i];
        uint32_t cp = 0xFFFD;
        if (b0 < 0x80) {
            cp = b0;
            i += 1;
        } else if ((b0 & 0xE0) == 0xC0 && i + 1 < byte_len && (s[i + 1] & 0xC0) == 0x80) {
            uint32_t v = ((uint32_t)(b0 & 0x1F) << 6) | (uint32_t)(s[i + 1] & 0x3F);
            cp = (v >= 0x80) ? v : 0xFFFD;
            i += 2;
        } else if ((b0 & 0xF0) == 0xE0 && i + 2 < byte_len && (s[i + 1] & 0xC0) == 0x80 && (s[i + 2] & 0xC0) == 0x80) {
            uint32_t v = ((uint32_t)(b0 & 0x0F) << 12) | ((uint32_t)(s[i + 1] & 0x3F) << 6) | (uint32_t)(s[i + 2] & 0x3F);
            cp = (v >= 0x800 && !(v >= 0xD800 && v <= 0xDFFF)) ? v : 0xFFFD;
            i += 3;
        } else if ((b0 & 0xF8) == 0xF0 && i + 3 < byte_len && (s[i + 1] & 0xC0) == 0x80 && (s[i + 2] & 0xC0) == 0x80 && (s[i + 3] & 0xC0) == 0x80) {
            uint32_t v = ((uint32_t)(b0 & 0x07) << 18) | ((uint32_t)(s[i + 1] & 0x3F) << 12) | ((uint32_t)(s[i + 2] & 0x3F) << 6) | (uint32_t)(s[i + 3] & 0x3F);
            cp = (v >= 0x10000 && v <= 0x10FFFF) ? v : 0xFFFD;
            i += 4;
        } else {
            i += 1;
        }
        if (cp <= 0xFFFF) {
            u16[out_len++] = (jchar)cp;
        } else {
            cp -= 0x10000;
            u16[out_len++] = (jchar)(0xD800 + (cp >> 10));
            u16[out_len++] = (jchar)(0xDC00 + (cp & 0x3FF));
        }
    }
    jstring res = (*env)->NewString(env, u16, out_len);
    if (!res) {
        clear_exception(env);
    }
    if (u16 != stack_buf) {
        free(u16);
    }
    return res;
}

static void c_on_state(void *ud, int32_t code, const char *route, const char *detail) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_state_mid) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jstring jroute = new_jstring_from_utf8(env, route ? route : "");
    jstring jdetail = new_jstring_from_utf8(env, detail ? detail : "");
    if (jroute && jdetail) {
        (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_state_mid, code, jroute, jdetail);
        clear_exception(env);
    }
    if (jroute) (*env)->DeleteLocalRef(env, jroute);
    if (jdetail) (*env)->DeleteLocalRef(env, jdetail);
}

static void c_on_video(void *ud, uint8_t codec, bool kf, uint32_t fid, uint32_t ts, const uint8_t *data, size_t len) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_video_mid || !data || len == 0 || len > (size_t)INT_MAX) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jbyteArray arr = (*env)->NewByteArray(env, (jsize)len);
    if (!arr) {
        clear_exception(env);
        return;
    }
    (*env)->SetByteArrayRegion(env, arr, 0, (jsize)len, (const jbyte *)data);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_video_mid,
        (jint)codec, (jboolean)kf, (jint)fid, (jint)ts, arr);
    clear_exception(env);
    (*env)->DeleteLocalRef(env, arr);
}

static void c_on_audio(void *ud, uint32_t sr, uint16_t ch, const int16_t *pcm, size_t count) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_audio_mid || !pcm || count == 0 || count > (size_t)INT_MAX) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jshortArray arr = (*env)->NewShortArray(env, (jsize)count);
    if (!arr) {
        clear_exception(env);
        return;
    }
    (*env)->SetShortArrayRegion(env, arr, 0, (jsize)count, (const jshort *)pcm);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_audio_mid, (jint)sr, (jint)ch, arr);
    clear_exception(env);
    (*env)->DeleteLocalRef(env, arr);
}

static void c_on_telemetry(void *ud, float rtt, float fps, float kbps, uint32_t fec, int32_t route) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_telemetry_mid) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_telemetry_mid, rtt, fps, kbps, (jint)fec, route);
    clear_exception(env);
}

static void c_on_event_json(void *ud, const char *json) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_event_json_mid || !json) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jstring jjson = new_jstring_from_utf8(env, json);
    if (jjson) {
        (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_event_json_mid, jjson);
        clear_exception(env);
        (*env)->DeleteLocalRef(env, jjson);
    }
}

JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeCreate(JNIEnv *env, jobject thiz, jstring idPath) {
    (void)thiz;
    const char *path = idPath ? (*env)->GetStringUTFChars(env, idPath, NULL) : NULL;
    QlinkClient *cli = qlink_client_create(path);
    if (path) (*env)->ReleaseStringUTFChars(env, idPath, path);
    return (jlong)(uintptr_t)cli;
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeDeviceId(JNIEnv *env, jobject thiz, jlong handle) {
    (void)thiz;
    char buf[64] = {0};
    if (handle != 0) {
        qlink_client_device_id((const QlinkClient *)(uintptr_t)handle, buf, sizeof(buf));
    }
    return new_jstring_from_utf8(env, buf);
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeSignBindDeviceJson(
    JNIEnv *env, jobject thiz, jlong handle, jstring jAccountId
) {
    (void)thiz;
    if (!handle || !jAccountId) return new_jstring_from_utf8(env, "");
    const char *account_id = (*env)->GetStringUTFChars(env, jAccountId, NULL);
    if (!account_id) {
        clear_exception(env);
        return new_jstring_from_utf8(env, "");
    }
    char buf[512] = {0};
    int32_t n = qlink_client_sign_bind_device_json(
        (const QlinkClient *)(uintptr_t)handle, account_id, buf, sizeof(buf)
    );
    (*env)->ReleaseStringUTFChars(env, jAccountId, account_id);
    return new_jstring_from_utf8(env, n > 0 ? buf : "");
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeNotifyNetworkChanged(
    JNIEnv *env, jclass cls
) {
    (void)env;
    (void)cls;
    qlink_client_notify_network_changed();
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetAssistCode(JNIEnv *env, jobject thiz, jlong handle, jstring jCode) {
    (void)thiz;
    if (!handle) return;
    const char *code = jCode ? (*env)->GetStringUTFChars(env, jCode, NULL) : NULL;
    qlink_client_set_assist_code((QlinkClient *)(uintptr_t)handle, code);
    if (code) (*env)->ReleaseStringUTFChars(env, jCode, code);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetAllowPureRelay(JNIEnv *env, jobject thiz, jlong handle, jboolean allow) {
    (void)env;
    (void)thiz;
    if (!handle) return;
    qlink_client_set_allow_pure_relay((QlinkClient *)(uintptr_t)handle, allow == JNI_TRUE);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSubmitAssistCode(JNIEnv *env, jobject thiz, jlong handle, jstring jCode) {
    (void)thiz;
    if (!handle || !jCode) return -1;
    const char *code = (*env)->GetStringUTFChars(env, jCode, NULL);
    int32_t rc = qlink_client_submit_assist_code((QlinkClient *)(uintptr_t)handle, code);
    (*env)->ReleaseStringUTFChars(env, jCode, code);
    return rc;
}

static void destroy_callback_ctx(JNIEnv *env, AndroidCallbackCtx *ctx) {
    if (!ctx) return;
    if (ctx->listener_global && env) {
        (*env)->DeleteGlobalRef(env, ctx->listener_global);
        ctx->listener_global = NULL;
    }
    free(ctx);
}

JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeConnect(
    JNIEnv *env, jobject thiz, jlong handle, jstring hubUrl, jstring targetId, jstring stunAddr, jboolean forceRelay, jboolean relayAssist, jobject listener
) {
    (void)thiz;
    if (handle == 0 || !hubUrl || !targetId || !listener) return 0;
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)calloc(1, sizeof(AndroidCallbackCtx));
    if (!ctx) return 0;
    if ((*env)->GetJavaVM(env, &ctx->vm) != JNI_OK || !ctx->vm) {
        destroy_callback_ctx(env, ctx);
        clear_exception(env);
        return 0;
    }
    ctx->listener_global = (*env)->NewGlobalRef(env, listener);
    if (!ctx->listener_global) {
        destroy_callback_ctx(env, ctx);
        clear_exception(env);
        return 0;
    }
    jclass cls = (*env)->GetObjectClass(env, listener);
    if (!cls) {
        destroy_callback_ctx(env, ctx);
        clear_exception(env);
        return 0;
    }
    ctx->on_state_mid = (*env)->GetMethodID(env, cls, "onState", "(ILjava/lang/String;Ljava/lang/String;)V");
    ctx->on_video_mid = (*env)->GetMethodID(env, cls, "onVideoFrame", "(IZII[B)V");
    ctx->on_audio_mid = (*env)->GetMethodID(env, cls, "onAudioPcm", "(II[S)V");
    ctx->on_telemetry_mid = (*env)->GetMethodID(env, cls, "onTelemetry", "(FFFII)V");
    ctx->on_event_json_mid = (*env)->GetMethodID(env, cls, "onEventJson", "(Ljava/lang/String;)V");
    clear_exception(env);
    (*env)->DeleteLocalRef(env, cls);

    const char *c_hub = (*env)->GetStringUTFChars(env, hubUrl, NULL);
    const char *c_target = (*env)->GetStringUTFChars(env, targetId, NULL);
    const char *c_stun = stunAddr ? (*env)->GetStringUTFChars(env, stunAddr, NULL) : NULL;
    if (!c_hub || !c_target || (stunAddr && !c_stun)) {
        if (c_hub) (*env)->ReleaseStringUTFChars(env, hubUrl, c_hub);
        if (c_target) (*env)->ReleaseStringUTFChars(env, targetId, c_target);
        if (c_stun) (*env)->ReleaseStringUTFChars(env, stunAddr, c_stun);
        destroy_callback_ctx(env, ctx);
        clear_exception(env);
        return 0;
    }

    QlinkClient *client = (QlinkClient *)(uintptr_t)handle;
    qlink_client_set_event_callback(client, ctx, c_on_event_json);
    QlinkCallbacks cbs = { ctx, c_on_state, c_on_video, c_on_audio, c_on_telemetry };
    int32_t rc = qlink_client_connect_ex(
        client, c_hub, c_target, c_stun, forceRelay == JNI_TRUE, relayAssist == JNI_TRUE, cbs
    );

    (*env)->ReleaseStringUTFChars(env, hubUrl, c_hub);
    (*env)->ReleaseStringUTFChars(env, targetId, c_target);
    if (c_stun) (*env)->ReleaseStringUTFChars(env, stunAddr, c_stun);

    // Stage 6 (QLK-053): If connect_ex fails, clear event_cb and release ctx + GlobalRef immediately!
    if (rc != 0) {
        qlink_client_set_event_callback(client, NULL, NULL);
        destroy_callback_ctx(env, ctx);
        return 0;
    }
    return (jlong)(uintptr_t)ctx;
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMouseAbs(JNIEnv *e, jobject t, jlong h, jfloat x, jfloat y) {
    (void)e; (void)t; if (h) qlink_client_send_mouse_abs((QlinkClient *)(uintptr_t)h, x, y);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMouseRel(JNIEnv *e, jobject t, jlong h, jint dx, jint dy) {
    (void)e; (void)t; if (h) qlink_client_send_mouse_rel((QlinkClient *)(uintptr_t)h, dx, dy);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMouseButton(JNIEnv *e, jobject t, jlong h, jint b, jboolean p) {
    (void)e; (void)t; if (h) qlink_client_send_mouse_button((QlinkClient *)(uintptr_t)h, (uint32_t)b, p == JNI_TRUE);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMouseWheel(JNIEnv *e, jobject t, jlong h, jint dx, jint dy) {
    (void)e; (void)t; if (h) qlink_client_send_mouse_wheel((QlinkClient *)(uintptr_t)h, dx, dy);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendKey(JNIEnv *e, jobject t, jlong h, jint vk, jint sc, jboolean p) {
    (void)e; (void)t; if (h) qlink_client_send_key((QlinkClient *)(uintptr_t)h, (uint32_t)vk, (uint32_t)sc, p == JNI_TRUE);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendText(JNIEnv *env, jobject t, jlong h, jstring text) {
    (void)t;
    if (!h || !text) return;
    const char *utf = (*env)->GetStringUTFChars(env, text, NULL);
    qlink_client_send_text((QlinkClient *)(uintptr_t)h, utf);
    (*env)->ReleaseStringUTFChars(env, text, utf);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeRequestIdr(JNIEnv *e, jobject t, jlong h) {
    (void)e; (void)t; if (h) qlink_client_request_idr((QlinkClient *)(uintptr_t)h);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetVideoCaps(
    JNIEnv *e, jobject t, jlong h, jint codecMask, jint maxW, jint maxH, jint maxFps
) {
    (void)e; (void)t;
    if (h) qlink_client_set_video_caps((QlinkClient *)(uintptr_t)h, (uint32_t)codecMask, (uint32_t)maxW, (uint32_t)maxH, (uint32_t)maxFps);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetQualityIntent(
    JNIEnv *e, jobject t, jlong h, jint mode, jint manualBitrateKbps, jint maxFps, jint manualScalePct, jboolean allow444
) {
    (void)e; (void)t;
    if (h) qlink_client_set_quality_intent((QlinkClient *)(uintptr_t)h, (int32_t)mode, (uint32_t)manualBitrateKbps, (uint32_t)maxFps, (uint32_t)manualScalePct, allow444 == JNI_TRUE);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeReportThermalState(JNIEnv *e, jobject t, jlong h, jint level) {
    (void)e; (void)t;
    if (h) qlink_client_report_thermal_state((QlinkClient *)(uintptr_t)h, (uint32_t)level);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeRequestCodecFallback(
    JNIEnv *env, jobject t, jlong h, jint fromCodec, jint toCodec, jstring jReason
) {
    (void)t;
    if (!h) return;
    const char *reason = jReason ? (*env)->GetStringUTFChars(env, jReason, NULL) : NULL;
    qlink_client_request_codec_fallback((QlinkClient *)(uintptr_t)h, (uint8_t)fromCodec, (uint8_t)toCodec, reason);
    if (reason) (*env)->ReleaseStringUTFChars(env, jReason, reason);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendHostCommand(JNIEnv *env, jobject t, jlong h, jint action, jboolean enabled, jstring jArg) {
    (void)t;
    if (!h) return;
    const char *arg = jArg ? (*env)->GetStringUTFChars(env, jArg, NULL) : NULL;
    qlink_client_send_host_command((QlinkClient *)(uintptr_t)h, (int32_t)action, enabled == JNI_TRUE, arg);
    if (arg) (*env)->ReleaseStringUTFChars(env, jArg, arg);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendAnnotationStroke(
    JNIEnv *env, jobject t, jlong h, jlong strokeId, jint colorArgb, jfloat thickness, jfloatArray jPointsXy
) {
    (void)t;
    if (!h || !jPointsXy) return;
    jsize len = (*env)->GetArrayLength(env, jPointsXy);
    if (len < 2) return;
    jfloat *ptr = (*env)->GetFloatArrayElements(env, jPointsXy, NULL);
    if (ptr) {
        qlink_client_send_annotation_stroke(
            (QlinkClient *)(uintptr_t)h,
            (uint64_t)strokeId,
            (uint32_t)colorArgb,
            (float)thickness,
            (const float *)ptr,
            (size_t)(len / 2)
        );
        (*env)->ReleaseFloatArrayElements(env, jPointsXy, ptr, JNI_ABORT);
    }
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeClearAnnotations(JNIEnv *e, jobject t, jlong h) {
    (void)e; (void)t;
    if (h) qlink_client_clear_annotations((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendGamepad(
    JNIEnv *e, jobject t, jlong h, jint slot, jint buttons, jint lt, jint rt, jint lx, jint ly, jint rx, jint ry
) {
    (void)e; (void)t;
    if (h) qlink_client_send_gamepad((QlinkClient *)(uintptr_t)h, (uint32_t)slot, (uint32_t)buttons, (uint32_t)lt, (uint32_t)rt, lx, ly, rx, ry);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendClipboard(JNIEnv *env, jobject t, jlong h, jstring jText) {
    (void)t;
    if (!h || !jText) return;
    const char *utf = (*env)->GetStringUTFChars(env, jText, NULL);
    qlink_client_send_clipboard((QlinkClient *)(uintptr_t)h, utf);
    (*env)->ReleaseStringUTFChars(env, jText, utf);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMicPcm(JNIEnv *env, jobject t, jlong h, jshortArray jPcm) {
    (void)t;
    if (!h || !jPcm) return;
    jsize len = (*env)->GetArrayLength(env, jPcm);
    if (len <= 0) return;
    jshort *ptr = (*env)->GetShortArrayElements(env, jPcm, NULL);
    if (ptr) {
        qlink_client_send_mic_pcm((QlinkClient *)(uintptr_t)h, (const int16_t *)ptr, (size_t)len);
        (*env)->ReleaseShortArrayElements(env, jPcm, ptr, JNI_ABORT);
    }
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyOpen(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jSid, jint cols, jint rows, jboolean forceRelay
) {
    (void)t;
    if (!h || !jHub || !jTarget) return -1;
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *sid = jSid ? (*env)->GetStringUTFChars(env, jSid, NULL) : "mobile-main";
    int32_t rc = qlink_client_pty_open((QlinkClient *)(uintptr_t)h, hub, target, sid, (uint16_t)cols, (uint16_t)rows, forceRelay == JNI_TRUE);
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    if (jSid) (*env)->ReleaseStringUTFChars(env, jSid, sid);
    return rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyWrite(JNIEnv *env, jobject t, jlong h, jstring jData) {
    (void)t;
    if (!h || !jData) return -1;
    const char *utf = (*env)->GetStringUTFChars(env, jData, NULL);
    int32_t rc = qlink_client_pty_write((QlinkClient *)(uintptr_t)h, utf);
    (*env)->ReleaseStringUTFChars(env, jData, utf);
    return rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyResize(JNIEnv *e, jobject t, jlong h, jint cols, jint rows) {
    (void)e; (void)t;
    if (!h) return -1;
    return qlink_client_pty_resize((QlinkClient *)(uintptr_t)h, (uint16_t)cols, (uint16_t)rows);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyClose(JNIEnv *e, jobject t, jlong h) {
    (void)e; (void)t;
    if (h) qlink_client_pty_close((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativePortForwardStart(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jint localPort, jstring jRemoteHost, jint remotePort, jboolean forceRelay
) {
    (void)t;
    if (!h || !jHub || !jTarget) return (*env)->NewStringUTF(env, "ERR:invalid arguments");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *rhost = jRemoteHost ? (*env)->GetStringUTFChars(env, jRemoteHost, NULL) : "127.0.0.1";
    char buf[512] = {0};
    int32_t rc = qlink_client_port_forward_start(
        (QlinkClient *)(uintptr_t)h, hub, target, (uint16_t)localPort, rhost, (uint16_t)remotePort, forceRelay == JNI_TRUE, buf, sizeof(buf)
    );
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    if (jRemoteHost) (*env)->ReleaseStringUTFChars(env, jRemoteHost, rhost);
    char out[600];
    if (rc > 0) {
        snprintf(out, sizeof(out), "OK:%d:%s", rc, buf);
    } else {
        snprintf(out, sizeof(out), "ERR:%s", buf[0] ? buf : "port forward failed");
    }
    return new_jstring_from_utf8(env, out);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePortForwardStop(JNIEnv *e, jobject t, jlong h, jint localPort) {
    (void)e; (void)t;
    if (!h) return -1;
    return qlink_client_port_forward_stop((QlinkClient *)(uintptr_t)h, (uint16_t)localPort);
}

static void json_escape_string(const char *src, char *dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    if (!src) { dst[0] = '\0'; return; }
    size_t i = 0;
    size_t j = 0;
    for (; src[i] != '\0' && j + 2 < dst_cap; ++i) {
        unsigned char c = (unsigned char)src[i];
        const char *esc = NULL;
        switch (c) {
            case '"':  esc = "\\\""; break;
            case '\\': esc = "\\\\"; break;
            case '\b': esc = "\\b";  break;
            case '\f': esc = "\\f";  break;
            case '\n': esc = "\\n";  break;
            case '\r': esc = "\\r";  break;
            case '\t': esc = "\\t";  break;
            default: break;
        }
        if (esc) {
            if (j + 2 >= dst_cap) break;
            dst[j++] = esc[0];
            dst[j++] = esc[1];
        } else if (c < 0x20) {
            if (j + 6 >= dst_cap) break;
            snprintf(dst + j, dst_cap - j, "\\u%04x", (unsigned int)c);
            j += 6;
        } else {
            dst[j++] = (char)c;
        }
    }
    /* Only roll back a partial trailing UTF-8 sequence when actually truncated */
    if (src[i] != '\0') {
        while (j > 0 && ((unsigned char)dst[j - 1] & 0xC0) == 0x80) {
            --j;
        }
        if (j > 0 && ((unsigned char)dst[j - 1] & 0x80) != 0) {
            --j;
        }
    }
    dst[j] = '\0';
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileList(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath, jboolean forceRelay
) {
    (void)t;
    if (!h || !jHub || !jTarget) return (*env)->NewStringUTF(env, "{\"error\":\"invalid arguments\"}");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *path = jPath ? (*env)->GetStringUTFChars(env, jPath, NULL) : "";
    size_t cap = 512 * 1024;
    char *buf = (char *)calloc(1, cap);
    jstring result = NULL;
    if (buf) {
        int32_t rc = qlink_client_file_list(
            (QlinkClient *)(uintptr_t)h, hub, target, path, forceRelay == JNI_TRUE, buf, cap
        );
        if (rc >= 0) {
            result = new_jstring_from_utf8(env, buf);
        } else {
            char escaped[896];
            json_escape_string(buf[0] ? buf : "list failed", escaped, sizeof(escaped));
            char err[1024];
            snprintf(err, sizeof(err), "{\"error\":\"%s\"}", escaped);
            result = new_jstring_from_utf8(env, err);
        }
        free(buf);
    } else {
        result = (*env)->NewStringUTF(env, "{\"error\":\"out of memory\"}");
    }
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    if (jPath) (*env)->ReleaseStringUTFChars(env, jPath, path);
    return result;
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileDownload(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jRemote, jstring jLocal, jboolean forceRelay
) {
    (void)t;
    if (!h || !jHub || !jTarget || !jRemote || !jLocal) return (*env)->NewStringUTF(env, "ERR:invalid arguments");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *rpath = (*env)->GetStringUTFChars(env, jRemote, NULL);
    const char *lpath = (*env)->GetStringUTFChars(env, jLocal, NULL);
    char err[1024] = {0};
    int64_t bytes = qlink_client_file_download(
        (QlinkClient *)(uintptr_t)h, hub, target, rpath, lpath, forceRelay == JNI_TRUE, err, sizeof(err)
    );
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    (*env)->ReleaseStringUTFChars(env, jRemote, rpath);
    (*env)->ReleaseStringUTFChars(env, jLocal, lpath);
    char out[1100];
    if (bytes >= 0) {
        snprintf(out, sizeof(out), "OK:%lld", (long long)bytes);
    } else {
        snprintf(out, sizeof(out), "ERR:%s", err[0] ? err : "download failed");
    }
    return new_jstring_from_utf8(env, out);
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileUpload(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jLocal, jstring jRemote, jboolean forceRelay
) {
    (void)t;
    if (!h || !jHub || !jTarget || !jLocal || !jRemote) return (*env)->NewStringUTF(env, "ERR:invalid arguments");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *lpath = (*env)->GetStringUTFChars(env, jLocal, NULL);
    const char *rpath = (*env)->GetStringUTFChars(env, jRemote, NULL);
    char err[1024] = {0};
    int64_t bytes = qlink_client_file_upload(
        (QlinkClient *)(uintptr_t)h, hub, target, lpath, rpath, forceRelay == JNI_TRUE, err, sizeof(err)
    );
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    (*env)->ReleaseStringUTFChars(env, jLocal, lpath);
    (*env)->ReleaseStringUTFChars(env, jRemote, rpath);
    char out[1100];
    if (bytes >= 0) {
        snprintf(out, sizeof(out), "OK:%lld", (long long)bytes);
    } else {
        snprintf(out, sizeof(out), "ERR:%s", err[0] ? err : "upload failed");
    }
    return new_jstring_from_utf8(env, out);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeDisconnect(JNIEnv *env, jobject t, jlong h, jlong ctxPtr) {
    (void)t;
    if (h) {
        qlink_client_set_event_callback((QlinkClient *)(uintptr_t)h, NULL, NULL);
        qlink_client_disconnect((QlinkClient *)(uintptr_t)h);
    }
    if (ctxPtr != 0) {
        AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)(uintptr_t)ctxPtr;
        destroy_callback_ctx(env, ctx);
    }
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeDestroy(JNIEnv *e, jobject t, jlong h) {
    (void)e; (void)t; if (h) qlink_client_destroy((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeInitDevLog(
    JNIEnv *env, jclass cls, jlong h, jstring jDir, jstring jPlatform, jboolean isDev
) {
    (void)cls;
    const char *dir = jDir ? (*env)->GetStringUTFChars(env, jDir, NULL) : "";
    const char *plat = jPlatform ? (*env)->GetStringUTFChars(env, jPlatform, NULL) : "android";
    int32_t rc = qlink_client_init_dev_log(
        (QlinkClient *)(uintptr_t)h, dir, plat, isDev == JNI_TRUE
    );
    if (jDir) (*env)->ReleaseStringUTFChars(env, jDir, dir);
    if (jPlatform) (*env)->ReleaseStringUTFChars(env, jPlatform, plat);
    return (jint)rc;
}

JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeLogEvent(
    JNIEnv *env, jclass cls, jlong h,
    jstring jLevel, jstring jPhase, jstring jDomain, jstring jAction,
    jstring jOutcome, jlong durationMs, jstring jTraceId, jstring jDataJson
) {
    (void)cls;
    const char *level = jLevel ? (*env)->GetStringUTFChars(env, jLevel, NULL) : "INFO";
    const char *phase = jPhase ? (*env)->GetStringUTFChars(env, jPhase, NULL) : "IDLE";
    const char *domain = jDomain ? (*env)->GetStringUTFChars(env, jDomain, NULL) : "app";
    const char *action = jAction ? (*env)->GetStringUTFChars(env, jAction, NULL) : "event";
    const char *outcome = jOutcome ? (*env)->GetStringUTFChars(env, jOutcome, NULL) : "ok";
    const char *trace = jTraceId ? (*env)->GetStringUTFChars(env, jTraceId, NULL) : "";
    const char *data = jDataJson ? (*env)->GetStringUTFChars(env, jDataJson, NULL) : "";
    uint64_t seq = qlink_client_log_event(
        (QlinkClient *)(uintptr_t)h, level, phase, domain, action, outcome,
        (uint64_t)(durationMs < 0 ? 0 : durationMs), trace, data
    );
    if (jLevel) (*env)->ReleaseStringUTFChars(env, jLevel, level);
    if (jPhase) (*env)->ReleaseStringUTFChars(env, jPhase, phase);
    if (jDomain) (*env)->ReleaseStringUTFChars(env, jDomain, domain);
    if (jAction) (*env)->ReleaseStringUTFChars(env, jAction, action);
    if (jOutcome) (*env)->ReleaseStringUTFChars(env, jOutcome, outcome);
    if (jTraceId) (*env)->ReleaseStringUTFChars(env, jTraceId, trace);
    if (jDataJson) (*env)->ReleaseStringUTFChars(env, jDataJson, data);
    return (jlong)seq;
}

JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeMarkAnomaly(
    JNIEnv *env, jclass cls, jlong h, jstring jNote
) {
    (void)cls;
    const char *note = jNote ? (*env)->GetStringUTFChars(env, jNote, NULL) : "";
    uint64_t seq = qlink_client_mark_anomaly((QlinkClient *)(uintptr_t)h, note);
    if (jNote) (*env)->ReleaseStringUTFChars(env, jNote, note);
    return (jlong)seq;
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativePollDiagEvents(
    JNIEnv *env, jclass cls, jlong h, jlong sinceSeq
) {
    (void)cls;
    size_t cap = 256 * 1024;
    char *buf = (char *)calloc(1, cap);
    if (!buf) return (*env)->NewStringUTF(env, "{}");
    int32_t n = qlink_client_poll_diag_events(
        (QlinkClient *)(uintptr_t)h, (uint64_t)(sinceSeq < 0 ? 0 : sinceSeq), buf, cap
    );
    jstring res = new_jstring_from_utf8(env, n > 0 ? buf : "{}");
    free(buf);
    return res;
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeClearDiagEvents(
    JNIEnv *env, jclass cls, jlong h
) {
    (void)env; (void)cls;
    qlink_client_clear_diag_events((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeExportDiagnostics(
    JNIEnv *env, jclass cls, jlong h, jstring jOutPath, jboolean sliceOnly
) {
    (void)cls;
    if (!jOutPath) return -1;
    const char *outPath = (*env)->GetStringUTFChars(env, jOutPath, NULL);
    int32_t rc = qlink_client_export_diagnostics(
        (QlinkClient *)(uintptr_t)h, outPath, sliceOnly == JNI_TRUE
    );
    (*env)->ReleaseStringUTFChars(env, jOutPath, outPath);
    return (jint)rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetStage7Capture(
    JNIEnv *env, jclass cls, jboolean enabled, jboolean rawIp
) {
    (void)env; (void)cls;
    return (jint)qlink_client_set_stage7_capture(enabled == JNI_TRUE, rawIp == JNI_TRUE);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeClearStage7Capture(
    JNIEnv *env, jclass cls
) {
    (void)env; (void)cls;
    return (jint)qlink_client_clear_stage7_capture();
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeGetStage7Status(
    JNIEnv *env, jclass cls
) {
    (void)cls;
    char buf[2048];
    int32_t n = qlink_client_get_stage7_status(buf, sizeof(buf));
    return new_jstring_from_utf8(env, n > 0 ? buf : "{}");
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeStartAutoTest(
    JNIEnv *env, jobject t, jlong h
) {
    (void)env; (void)t;
    if (!h) return -1;
    return (jint)qlink_client_start_auto_test((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeStopAutoTest(
    JNIEnv *env, jobject t, jlong h
) {
    (void)env; (void)t;
    if (h) qlink_client_stop_auto_test((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeAutoTestStatus(
    JNIEnv *env, jobject t, jlong h
) {
    (void)t;
    if (!h) return (*env)->NewStringUTF(env, "{}");
    size_t cap = 64 * 1024;
    char *buf = (char *)calloc(1, cap);
    if (!buf) return (*env)->NewStringUTF(env, "{}");
    int32_t n = qlink_client_auto_test_status((QlinkClient *)(uintptr_t)h, buf, cap);
    jstring res = new_jstring_from_utf8(env, n > 0 ? buf : "{}");
    free(buf);
    return res;
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeRecordDecodePresent(
    JNIEnv *env, jobject t, jlong h, jfloat decMs, jfloat presentMs
) {
    (void)env; (void)t;
    if (h) qlink_client_record_decode_present((QlinkClient *)(uintptr_t)h, decMs, presentMs);
}
