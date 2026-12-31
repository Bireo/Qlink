#include <jni.h>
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

/* Safely converts standard UTF-8 (including 4-byte emoji / supplementary Unicode) to a Java
 * String via UTF-16 `NewString`, avoiding ART's fatal SIGABRT in `NewStringUTF` on 0xF0..0xF4! */
static jstring new_jstring_from_utf8(JNIEnv *env, const char *s) {
    if (!s) s = "";
    size_t len = strlen(s);
    if (len == 0) {
        return (*env)->NewString(env, NULL, 0);
    }
    jchar *buf = (jchar *)malloc((len + 1) * sizeof(jchar));
    if (!buf) {
        return (*env)->NewString(env, NULL, 0);
    }
    const unsigned char *p = (const unsigned char *)s;
    size_t i = 0;
    size_t out = 0;
    while (i < len) {
        unsigned char c = p[i];
        uint32_t cp = 0xFFFD;
        if (c < 0x80) {
            cp = c;
            i += 1;
        } else if ((c & 0xE0) == 0xC0 && i + 1 < len && (p[i + 1] & 0xC0) == 0x80) {
            uint32_t v = ((uint32_t)(c & 0x1F) << 6) | (uint32_t)(p[i + 1] & 0x3F);
            cp = (v >= 0x80) ? v : 0xFFFD;
            i += 2;
        } else if ((c & 0xF0) == 0xE0 && i + 2 < len &&
                   (p[i + 1] & 0xC0) == 0x80 && (p[i + 2] & 0xC0) == 0x80) {
            uint32_t v = ((uint32_t)(c & 0x0F) << 12) |
                         ((uint32_t)(p[i + 1] & 0x3F) << 6) |
                         (uint32_t)(p[i + 2] & 0x3F);
            cp = (v >= 0x800 && !(v >= 0xD800 && v <= 0xDFFF)) ? v : 0xFFFD;
            i += 3;
        } else if ((c & 0xF8) == 0xF0 && i + 3 < len &&
                   (p[i + 1] & 0xC0) == 0x80 && (p[i + 2] & 0xC0) == 0x80 &&
                   (p[i + 3] & 0xC0) == 0x80) {
            uint32_t v = ((uint32_t)(c & 0x07) << 18) |
                         ((uint32_t)(p[i + 1] & 0x3F) << 12) |
                         ((uint32_t)(p[i + 2] & 0x3F) << 6) |
                         (uint32_t)(p[i + 3] & 0x3F);
            cp = (v >= 0x10000 && v <= 0x10FFFF) ? v : 0xFFFD;
            i += 4;
        } else {
            i += 1;
        }
        if (cp <= 0xFFFF) {
            buf[out++] = (jchar)cp;
        } else {
            uint32_t u = cp - 0x10000;
            buf[out++] = (jchar)(0xD800 | (u >> 10));
            buf[out++] = (jchar)(0xDC00 | (u & 0x3FF));
        }
    }
    jstring js = (*env)->NewString(env, buf, (jsize)out);
    free(buf);
    return js;
}

static void c_on_state(void *ud, int32_t code, const char *route, const char *detail) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_state_mid) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jstring jroute = new_jstring_from_utf8(env, route ? route : "");
    jstring jdetail = new_jstring_from_utf8(env, detail ? detail : "");
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_state_mid, code, jroute, jdetail);
    clear_exception(env);
    if (jroute) (*env)->DeleteLocalRef(env, jroute);
    if (jdetail) (*env)->DeleteLocalRef(env, jdetail);
}

static void c_on_video(void *ud, uint8_t codec, bool kf, uint32_t fid, uint32_t ts, const uint8_t *data, size_t len) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_video_mid || !data || len == 0) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jbyteArray arr = (*env)->NewByteArray(env, (jsize)len);
    if (arr) {
        (*env)->SetByteArrayRegion(env, arr, 0, (jsize)len, (const jbyte *)data);
        (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_video_mid,
            (jint)codec, (jboolean)kf, (jint)fid, (jint)ts, arr);
        clear_exception(env);
        (*env)->DeleteLocalRef(env, arr);
    }
}

static void c_on_audio(void *ud, uint32_t sr, uint16_t ch, const int16_t *pcm, size_t count) {
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_audio_mid || !pcm || count == 0) return;
    JNIEnv *env = attach_env_cached(ctx->vm);
    if (!env) return;
    jshortArray arr = (*env)->NewShortArray(env, (jsize)count);
    if (arr) {
        (*env)->SetShortArrayRegion(env, arr, 0, (jsize)count, (const jshort *)pcm);
        (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_audio_mid, (jint)sr, (jint)ch, arr);
        clear_exception(env);
        (*env)->DeleteLocalRef(env, arr);
    }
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
    if (idPath && !path) return 0;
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
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetAssistCode(JNIEnv *env, jobject thiz, jlong handle, jstring jCode) {
    (void)thiz;
    if (!handle) return;
    const char *code = jCode ? (*env)->GetStringUTFChars(env, jCode, NULL) : NULL;
    if (jCode && !code) return;
    qlink_client_set_assist_code((QlinkClient *)(uintptr_t)handle, code);
    if (code) (*env)->ReleaseStringUTFChars(env, jCode, code);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetAllowPureRelay(JNIEnv *env, jobject thiz, jlong handle, jboolean allow) {
    (void)env;
    (void)thiz;
    if (!handle) return;
    qlink_client_set_allow_pure_relay((QlinkClient *)(uintptr_t)handle, allow == JNI_TRUE);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetAllowCfRelay(JNIEnv *env, jobject thiz, jlong handle, jboolean allow) {
    (void)env;
    (void)thiz;
    if (!handle) return;
    qlink_client_set_allow_cf_relay((QlinkClient *)(uintptr_t)handle, allow == JNI_TRUE);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetCellularNetwork(JNIEnv *env, jobject thiz, jlong handle, jboolean isCellular) {
    (void)env;
    (void)thiz;
    if (!handle) return;
    qlink_client_set_cellular_network((QlinkClient *)(uintptr_t)handle, isCellular == JNI_TRUE);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetForceTakeover(JNIEnv *env, jobject thiz, jlong handle, jboolean enable) {
    (void)env;
    (void)thiz;
    if (!handle) return;
    qlink_client_set_force_takeover((QlinkClient *)(uintptr_t)handle, enable == JNI_TRUE);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetSenderName(JNIEnv *env, jobject thiz, jlong handle, jstring jName) {
    (void)thiz;
    if (!handle) return;
    const char *name = jName ? (*env)->GetStringUTFChars(env, jName, NULL) : NULL;
    if (jName && !name) return;
    qlink_client_set_sender_name((QlinkClient *)(uintptr_t)handle, name);
    if (name) (*env)->ReleaseStringUTFChars(env, jName, name);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSubmitAssistCode(JNIEnv *env, jobject thiz, jlong handle, jstring jCode) {
    (void)thiz;
    if (!handle || !jCode) return -1;
    const char *code = (*env)->GetStringUTFChars(env, jCode, NULL);
    if (!code) return -1;
    int32_t rc = qlink_client_submit_assist_code((QlinkClient *)(uintptr_t)handle, code);
    (*env)->ReleaseStringUTFChars(env, jCode, code);
    return rc;
}

JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetEventListener(
    JNIEnv *env, jobject thiz, jlong handle, jobject listener
) {
    (void)thiz;
    if (handle == 0 || !listener) return 0;
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)calloc(1, sizeof(AndroidCallbackCtx));
    if (!ctx) return 0;
    (*env)->GetJavaVM(env, &ctx->vm);
    ctx->listener_global = (*env)->NewGlobalRef(env, listener);
    jclass cls = (*env)->GetObjectClass(env, listener);
    ctx->on_event_json_mid = (*env)->GetMethodID(env, cls, "onEventJson", "(Ljava/lang/String;)V");
    clear_exception(env);
    (*env)->DeleteLocalRef(env, cls);
    qlink_client_set_event_callback((QlinkClient *)(uintptr_t)handle, ctx, c_on_event_json);
    return (jlong)(uintptr_t)ctx;
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeClearEventListener(
    JNIEnv *env, jobject thiz, jlong handle, jlong evtCtxPtr
) {
    (void)thiz;
    if (handle != 0) {
        qlink_client_set_event_callback((QlinkClient *)(uintptr_t)handle, NULL, NULL);
    }
    if (evtCtxPtr != 0) {
        AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)(uintptr_t)evtCtxPtr;
        if (ctx->listener_global) {
            (*env)->DeleteGlobalRef(env, ctx->listener_global);
        }
        free(ctx);
    }
}

JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeConnect(
    JNIEnv *env, jobject thiz, jlong handle, jstring hubUrl, jstring targetId, jstring stunAddr, jboolean forceRelay, jboolean relayAssist, jobject listener
) {
    (void)thiz;
    if (handle == 0 || !hubUrl || !targetId || !listener) return 0;
    AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)calloc(1, sizeof(AndroidCallbackCtx));
    if (!ctx) return 0;
    (*env)->GetJavaVM(env, &ctx->vm);
    ctx->listener_global = (*env)->NewGlobalRef(env, listener);
    jclass cls = (*env)->GetObjectClass(env, listener);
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
        if (ctx->listener_global) (*env)->DeleteGlobalRef(env, ctx->listener_global);
        free(ctx);
        return 0;
    }

    // Event callback is managed persistently via `nativeSetEventListener` so standalone tools
    // (Terminal / File Transfer) keep receiving events before/after desktop sessions.
    QlinkCallbacks cbs = { ctx, c_on_state, c_on_video, c_on_audio, c_on_telemetry };
    qlink_client_connect_ex((QlinkClient *)(uintptr_t)handle, c_hub, c_target, c_stun, forceRelay == JNI_TRUE, relayAssist == JNI_TRUE, cbs);

    (*env)->ReleaseStringUTFChars(env, hubUrl, c_hub);
    (*env)->ReleaseStringUTFChars(env, targetId, c_target);
    if (c_stun) (*env)->ReleaseStringUTFChars(env, stunAddr, c_stun);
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
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMouseButtonAt(JNIEnv *e, jobject t, jlong h, jfloat x, jfloat y, jint b, jboolean p) {
    (void)e; (void)t; if (h) qlink_client_send_mouse_button_at((QlinkClient *)(uintptr_t)h, x, y, (uint32_t)b, p == JNI_TRUE);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMouseWheel(JNIEnv *e, jobject t, jlong h, jint dx, jint dy) {
    (void)e; (void)t; if (h) qlink_client_send_mouse_wheel((QlinkClient *)(uintptr_t)h, dx, dy);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendTouchFrame(
    JNIEnv *env, jobject t, jlong h, jintArray idsArr, jbyteArray phasesArr, jfloatArray xsArr, jfloatArray ysArr
) {
    (void)t;
    if (!h || !idsArr || !phasesArr || !xsArr || !ysArr) return;
    jsize n = (*env)->GetArrayLength(env, idsArr);
    if (n <= 0) return;
    if (n > 5) n = 5;
    if ((*env)->GetArrayLength(env, phasesArr) < n || (*env)->GetArrayLength(env, xsArr) < n || (*env)->GetArrayLength(env, ysArr) < n) return;
    jint idsBuf[5]; jbyte phBuf[5]; jfloat xsBuf[5]; jfloat ysBuf[5];
    uint32_t uIds[5]; uint8_t uPh[5];
    (*env)->GetIntArrayRegion(env, idsArr, 0, n, idsBuf);
    (*env)->GetByteArrayRegion(env, phasesArr, 0, n, phBuf);
    (*env)->GetFloatArrayRegion(env, xsArr, 0, n, xsBuf);
    (*env)->GetFloatArrayRegion(env, ysArr, 0, n, ysBuf);
    for (jsize i = 0; i < n; i++) { uIds[i] = (uint32_t)idsBuf[i]; uPh[i] = (uint8_t)phBuf[i]; }
    qlink_client_send_touch_frame((QlinkClient *)(uintptr_t)h, (size_t)n, uIds, uPh, xsBuf, ysBuf);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetVideoPaused(JNIEnv *e, jobject t, jlong h, jboolean paused) {
    (void)e; (void)t; if (h) qlink_client_set_video_paused((QlinkClient *)(uintptr_t)h, paused == JNI_TRUE);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendKey(JNIEnv *e, jobject t, jlong h, jint vk, jint sc, jboolean p) {
    (void)e; (void)t; if (h) qlink_client_send_key((QlinkClient *)(uintptr_t)h, (uint32_t)vk, (uint32_t)sc, p == JNI_TRUE);
}
// Kotlin supplies standard UTF-8. JNI modified UTF-8 splits supplementary
// characters into surrogate pairs, which the Rust UTF-8 reader rejects.
static char *copy_text_bytes(JNIEnv *env, jbyteArray bytes) {
    jsize len = (*env)->GetArrayLength(env, bytes);
    char *text = malloc((size_t)len + 1);
    if (!text) return NULL;
    (*env)->GetByteArrayRegion(env, bytes, 0, len, (jbyte *)text);
    if ((*env)->ExceptionCheck(env)) {
        free(text);
        return NULL;
    }
    text[len] = '\0';
    return text;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendText(JNIEnv *env, jobject t, jlong h, jbyteArray bytes) {
    (void)t;
    if (!h || !bytes) return 0;
    char *utf = copy_text_bytes(env, bytes);
    if (!utf) return 0;
    jint status = qlink_client_try_send_text((QlinkClient *)(uintptr_t)h, utf);
    free(utf);
    return status;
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
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeNotifyNetworkChanged(JNIEnv *e, jobject t) {
    (void)e; (void)t;
    qlink_client_notify_network_changed();
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeRequestCodecFallback(
    JNIEnv *env, jobject t, jlong h, jint fromCodec, jint toCodec, jstring jReason
) {
    (void)t;
    if (!h) return;
    const char *reason = jReason ? (*env)->GetStringUTFChars(env, jReason, NULL) : NULL;
    if (jReason && !reason) return;
    qlink_client_request_codec_fallback((QlinkClient *)(uintptr_t)h, (uint8_t)fromCodec, (uint8_t)toCodec, reason);
    if (reason) (*env)->ReleaseStringUTFChars(env, jReason, reason);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendHostCommand(JNIEnv *env, jobject t, jlong h, jint action, jboolean enabled, jstring jArg) {
    (void)t;
    if (!h) return;
    const char *arg = jArg ? (*env)->GetStringUTFChars(env, jArg, NULL) : NULL;
    if (jArg && !arg) return;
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

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendClipboard(JNIEnv *env, jobject t, jlong h, jbyteArray bytes) {
    (void)t;
    if (!h || !bytes) return;
    char *utf = copy_text_bytes(env, bytes);
    if (!utf) return;
    qlink_client_send_clipboard((QlinkClient *)(uintptr_t)h, utf);
    free(utf);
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

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMicPcmForTransport(
    JNIEnv *env, jobject t, jlong h, jshortArray jPcm, jlong epoch, jlong attempt
) {
    (void)t;
    if (!h || !jPcm) return -1;
    if (epoch <= 0 || attempt <= 0) return 1;
    jsize len = (*env)->GetArrayLength(env, jPcm);
    if (len <= 0 || len > 16384) return -1;
    jshort *ptr = (*env)->GetShortArrayElements(env, jPcm, NULL);
    if (!ptr) return -1;
    int32_t rc = qlink_client_send_mic_pcm_for_transport(
        (QlinkClient *)(uintptr_t)h, (const int16_t *)ptr, (size_t)len, (uint64_t)epoch, (uint64_t)attempt
    );
    (*env)->ReleaseShortArrayElements(env, jPcm, ptr, JNI_ABORT);
    return (jint)rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSetMicGenerationForTransport(
    JNIEnv *e, jobject t, jlong h, jlong epoch, jlong attempt, jlong generation, jboolean enabled
) {
    (void)e; (void)t;
    if (!h) return -1;
    if (epoch <= 0 || attempt <= 0 || generation <= 0) return 1;
    return (jint)qlink_client_set_mic_generation_for_transport(
        (QlinkClient *)(uintptr_t)h, (uint64_t)epoch, (uint64_t)attempt, (uint64_t)generation, enabled == JNI_TRUE
    );
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSendMicPcmForTransportGeneration(
    JNIEnv *env, jobject t, jlong h, jshortArray jPcm, jlong epoch, jlong attempt, jlong generation
) {
    (void)t;
    if (!h || !jPcm) return -1;
    if (epoch <= 0 || attempt <= 0 || generation <= 0) return 1;
    jsize len = (*env)->GetArrayLength(env, jPcm);
    if (len <= 0 || len > 16384) return -1;
    jshort *ptr = (*env)->GetShortArrayElements(env, jPcm, NULL);
    if (!ptr) return -1;
    int32_t rc = qlink_client_send_mic_pcm_for_transport_generation(
        (QlinkClient *)(uintptr_t)h, (const int16_t *)ptr, (size_t)len,
        (uint64_t)epoch, (uint64_t)attempt, (uint64_t)generation
    );
    (*env)->ReleaseShortArrayElements(env, jPcm, ptr, JNI_ABORT);
    return (jint)rc;
}

static jint pty_open_impl(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jSid, jint cols, jint rows, jboolean forceRelay, uint64_t ticket
) {
    (void)t;
    if (!h || !jHub || !jTarget) return -1;
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *sid = jSid ? (*env)->GetStringUTFChars(env, jSid, NULL) : "mobile-main";
    if (!hub || !target || (jSid && !sid)) {
        if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
        if (target) (*env)->ReleaseStringUTFChars(env, jTarget, target);
        if (jSid && sid) (*env)->ReleaseStringUTFChars(env, jSid, sid);
        return -1;
    }
    int32_t rc = qlink_client_pty_open_with_ticket((QlinkClient *)(uintptr_t)h, hub, target, sid, (uint16_t)cols, (uint16_t)rows, forceRelay == JNI_TRUE, ticket);
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    if (jSid) (*env)->ReleaseStringUTFChars(env, jSid, sid);
    return rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyOpen(
    JNIEnv *env, jobject t, jlong h, jstring hub, jstring target, jstring sid, jint cols, jint rows, jboolean relay
) { return pty_open_impl(env, t, h, hub, target, sid, cols, rows, relay, 0); }

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyOpenWithTicket(
    JNIEnv *env, jobject t, jlong h, jstring hub, jstring target, jstring sid, jint cols, jint rows,
    jboolean relay, jlong ticket
) {
    if (ticket <= 0) return -1;
    return pty_open_impl(env, t, h, hub, target, sid, cols, rows, relay, (uint64_t)ticket);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyWrite(JNIEnv *env, jobject t, jlong h, jstring jData) {
    (void)t;
    if (!h || !jData) return -1;
    const char *utf = (*env)->GetStringUTFChars(env, jData, NULL);
    if (!utf) return -1;
    int32_t rc = qlink_client_pty_write((QlinkClient *)(uintptr_t)h, utf);
    (*env)->ReleaseStringUTFChars(env, jData, utf);
    return rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyResize(JNIEnv *e, jobject t, jlong h, jint cols, jint rows) {
    (void)e; (void)t;
    if (!h) return -1;
    return qlink_client_pty_resize((QlinkClient *)(uintptr_t)h, (uint16_t)cols, (uint16_t)rows);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyWriteWithTicket(JNIEnv *env, jobject t, jlong h, jstring data, jlong ticket) {
    (void)t;
    if (!h || !data || ticket <= 0) return -1;
    const char *utf = (*env)->GetStringUTFChars(env, data, NULL);
    if (!utf) return -1;
    int32_t rc = qlink_client_pty_write_with_ticket((QlinkClient *)(uintptr_t)h, utf, (uint64_t)ticket);
    (*env)->ReleaseStringUTFChars(env, data, utf);
    return rc;
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyResizeWithTicket(JNIEnv *e, jobject t, jlong h, jint cols, jint rows, jlong ticket) {
    (void)e; (void)t;
    if (!h || ticket <= 0) return -1;
    return qlink_client_pty_resize_with_ticket((QlinkClient *)(uintptr_t)h, (uint16_t)cols, (uint16_t)rows, (uint64_t)ticket);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyClose(JNIEnv *e, jobject t, jlong h) {
    (void)e; (void)t;
    if (h) qlink_client_pty_close((QlinkClient *)(uintptr_t)h);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativePtyCloseWithTicket(JNIEnv *e, jobject t, jlong h, jlong ticket) {
    (void)e; (void)t;
    if (h && ticket > 0) qlink_client_pty_close_with_ticket((QlinkClient *)(uintptr_t)h, (uint64_t)ticket);
}

static jstring jni_tools_port_forward_start(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jint localPort, jstring jRemoteHost, jint remotePort, jboolean forceRelay, bool scoped, jlong generation) {
    (void)t;
    if (!h || !jHub || !jTarget) return (*env)->NewStringUTF(env, "ERR:invalid arguments");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *rhost = jRemoteHost ? (*env)->GetStringUTFChars(env, jRemoteHost, NULL) : "127.0.0.1";
    if (!hub || !target || (jRemoteHost && !rhost)) {
        if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
        if (target) (*env)->ReleaseStringUTFChars(env, jTarget, target);
        if (jRemoteHost && rhost) (*env)->ReleaseStringUTFChars(env, jRemoteHost, rhost);
        return (*env)->NewStringUTF(env, "ERR:out of memory");
    }
    char buf[512] = {0};
    int32_t rc = (scoped ? qlink_client_port_forward_start_for_tools_generation((QlinkClient *)(uintptr_t)h, hub, target, (uint16_t)localPort, rhost, (uint16_t)remotePort, forceRelay == JNI_TRUE, buf, sizeof(buf), (uint64_t)generation) : qlink_client_port_forward_start(
        (QlinkClient *)(uintptr_t)h, hub, target, (uint16_t)localPort, rhost, (uint16_t)remotePort, forceRelay == JNI_TRUE, buf, sizeof(buf)
    ));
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
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativePortForwardStart(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jint localPort, jstring jRemoteHost, jint remotePort, jboolean forceRelay) {
    return jni_tools_port_forward_start(env, t, h, jHub, jTarget, localPort, jRemoteHost, remotePort, forceRelay, false, 0);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativePortForwardStartForToolsGeneration(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jint localPort, jstring jRemoteHost, jint remotePort, jboolean forceRelay, jlong generation) {
    if (generation < 0) return (*env)->NewStringUTF(env, "ERR:scope changed");
    return jni_tools_port_forward_start(env, t, h, jHub, jTarget, localPort, jRemoteHost, remotePort, forceRelay, true, generation);
}

static jint jni_tools_port_forward_stop(JNIEnv *e, jobject t, jlong h, jint localPort, bool scoped, jlong generation) {
    (void)e; (void)t;
    if (!h) return -1;
    return (scoped ? qlink_client_port_forward_stop_for_tools_generation((QlinkClient *)(uintptr_t)h, (uint16_t)localPort, (uint64_t)generation) : qlink_client_port_forward_stop((QlinkClient *)(uintptr_t)h, (uint16_t)localPort));
}
JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePortForwardStop(JNIEnv *e, jobject t, jlong h, jint localPort) {
    return jni_tools_port_forward_stop(e, t, h, localPort, false, 0);
}
JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativePortForwardStopForToolsGeneration(JNIEnv *e, jobject t, jlong h, jint localPort, jlong generation) {
    if (generation < 0) return -6;
    return jni_tools_port_forward_stop(e, t, h, localPort, true, generation);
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

static jstring jni_tools_file_list(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath, jboolean forceRelay, bool scoped, jlong generation) {
    (void)t;
    if (!h || !jHub || !jTarget) return (*env)->NewStringUTF(env, "{\"error\":\"invalid arguments\"}");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *path = jPath ? (*env)->GetStringUTFChars(env, jPath, NULL) : "";
    if (!hub || !target || (jPath && !path)) {
        if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
        if (target) (*env)->ReleaseStringUTFChars(env, jTarget, target);
        if (jPath && path) (*env)->ReleaseStringUTFChars(env, jPath, path);
        return (*env)->NewStringUTF(env, "{\"error\":\"out of memory\"}");
    }
    size_t cap = 512 * 1024;
    char *buf = (char *)calloc(1, cap);
    jstring result = NULL;
    if (buf) {
        int32_t rc = (scoped ? qlink_client_file_list_for_tools_generation((QlinkClient *)(uintptr_t)h, hub, target, path, forceRelay == JNI_TRUE, buf, cap, (uint64_t)generation) : qlink_client_file_list(
            (QlinkClient *)(uintptr_t)h, hub, target, path, forceRelay == JNI_TRUE, buf, cap
        ));
        if (rc < -4) {
            // Rust signalled exact required capacity (-required_bytes) without truncating JSON!
            size_t needed = (size_t)(-(int64_t)rc);
            if (needed > cap && needed <= 32u * 1024u * 1024u) {
                char *bigger = (char *)calloc(1, needed);
                if (bigger) {
                    free(buf);
                    buf = bigger;
                    cap = needed;
                    rc = qlink_client_file_list(
                        (QlinkClient *)(uintptr_t)h, hub, target, path, forceRelay == JNI_TRUE, buf, cap
                    );
                }
            }
        }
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
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileList(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath, jboolean forceRelay) {
    return jni_tools_file_list(env, t, h, jHub, jTarget, jPath, forceRelay, false, 0);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileListForToolsGeneration(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath, jboolean forceRelay, jlong generation) {
    if (generation < 0) return (*env)->NewStringUTF(env, "{\"error\":\"scope changed\",\"error_kind\":\"scope_changed\"}");
    return jni_tools_file_list(env, t, h, jHub, jTarget, jPath, forceRelay, true, generation);
}

static jstring jni_tools_list_dir_page(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath,
    jint cursor, jint limit, jstring jQuery, jboolean forceRelay, bool scoped, jlong generation) {
    (void)t;
    if (!h || !jHub || !jTarget) {
        return (*env)->NewStringUTF(env, "{\"error\":\"invalid arguments\",\"error_kind\":\"io_error\"}");
    }
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *path = jPath ? (*env)->GetStringUTFChars(env, jPath, NULL) : "";
    const char *query = jQuery ? (*env)->GetStringUTFChars(env, jQuery, NULL) : "";
    if (!hub || !target || (jPath && !path) || (jQuery && !query)) {
        if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
        if (target) (*env)->ReleaseStringUTFChars(env, jTarget, target);
        if (jPath && path) (*env)->ReleaseStringUTFChars(env, jPath, path);
        if (jQuery && query) (*env)->ReleaseStringUTFChars(env, jQuery, query);
        return (*env)->NewStringUTF(env, "{\"error\":\"out of memory\",\"error_kind\":\"io_error\"}");
    }
    char *json_ptr = (scoped ? qlink_client_list_dir_page_for_tools_generation((QlinkClient *)(uintptr_t)h,
        hub,
        target,
        path,
        cursor < 0 ? 0u : (uint32_t)cursor,
        limit < 0 ? 0u : (uint32_t)limit,
        query,
        forceRelay == JNI_TRUE, (uint64_t)generation) : qlink_client_list_dir_page(
        (QlinkClient *)(uintptr_t)h,
        hub,
        target,
        path,
        cursor < 0 ? 0u : (uint32_t)cursor,
        limit < 0 ? 0u : (uint32_t)limit,
        query,
        forceRelay == JNI_TRUE
    ));
    jstring result = NULL;
    if (json_ptr) {
        result = new_jstring_from_utf8(env, json_ptr);
        qlink_string_free(json_ptr);
    } else {
        result = (*env)->NewStringUTF(env, "{\"error\":\"out of memory\",\"error_kind\":\"io_error\"}");
    }
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    if (jPath) (*env)->ReleaseStringUTFChars(env, jPath, path);
    if (jQuery) (*env)->ReleaseStringUTFChars(env, jQuery, query);
    return result;
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeListDirPage(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath,
    jint cursor, jint limit, jstring jQuery, jboolean forceRelay) {
    return jni_tools_list_dir_page(env, t, h, jHub, jTarget, jPath, cursor, limit, jQuery, forceRelay, false, 0);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeListDirPageForToolsGeneration(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jPath,
    jint cursor, jint limit, jstring jQuery, jboolean forceRelay, jlong generation) {
    if (generation < 0) return (*env)->NewStringUTF(env, "{\"error\":\"scope changed\",\"error_kind\":\"scope_changed\"}");
    return jni_tools_list_dir_page(env, t, h, jHub, jTarget, jPath, cursor, limit, jQuery, forceRelay, true, generation);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeEnableFileHost(
    JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jFileRoot, jstring jStunAddr
) {
    (void)t;
    if (!h || !jHub || !jFileRoot) return -1;
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *root = (*env)->GetStringUTFChars(env, jFileRoot, NULL);
    const char *stun = jStunAddr ? (*env)->GetStringUTFChars(env, jStunAddr, NULL) : NULL;
    int32_t rc = -1;
    if (hub && root && (!jStunAddr || stun)) {
        rc = qlink_client_enable_file_host((QlinkClient *)(uintptr_t)h, hub, root, stun);
    }
    if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
    if (root) (*env)->ReleaseStringUTFChars(env, jFileRoot, root);
    if (jStunAddr && stun) (*env)->ReleaseStringUTFChars(env, jStunAddr, stun);
    return (jint)rc;
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeDisableFileHost(
    JNIEnv *env, jobject t, jlong h
) {
    (void)env;
    (void)t;
    if (!h) return;
    qlink_client_disable_file_host((QlinkClient *)(uintptr_t)h);
}

static jstring jni_tools_file_download(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jRemote, jstring jLocal, jboolean forceRelay, bool scoped, jlong generation) {
    (void)t;
    if (!h || !jHub || !jTarget || !jRemote || !jLocal) return (*env)->NewStringUTF(env, "ERR:invalid arguments");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *rpath = (*env)->GetStringUTFChars(env, jRemote, NULL);
    const char *lpath = (*env)->GetStringUTFChars(env, jLocal, NULL);
    if (!hub || !target || !rpath || !lpath) {
        if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
        if (target) (*env)->ReleaseStringUTFChars(env, jTarget, target);
        if (rpath) (*env)->ReleaseStringUTFChars(env, jRemote, rpath);
        if (lpath) (*env)->ReleaseStringUTFChars(env, jLocal, lpath);
        return (*env)->NewStringUTF(env, "ERR:out of memory");
    }
    char err[1024] = {0};
    int64_t bytes = (scoped ? qlink_client_file_download_for_tools_generation((QlinkClient *)(uintptr_t)h, hub, target, rpath, lpath, forceRelay == JNI_TRUE, err, sizeof(err), (uint64_t)generation) : qlink_client_file_download(
        (QlinkClient *)(uintptr_t)h, hub, target, rpath, lpath, forceRelay == JNI_TRUE, err, sizeof(err)
    ));
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    (*env)->ReleaseStringUTFChars(env, jRemote, rpath);
    (*env)->ReleaseStringUTFChars(env, jLocal, lpath);
    char out[1100];
    if (bytes >= 0) {
        snprintf(out, sizeof(out), "OK:%lld", (long long)bytes);
    } else if (bytes == -2) {
        snprintf(out, sizeof(out), "PAUSED");
    } else {
        snprintf(out, sizeof(out), "ERR:%s", err[0] ? err : "download failed");
    }
    return new_jstring_from_utf8(env, out);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileDownload(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jRemote, jstring jLocal, jboolean forceRelay) {
    return jni_tools_file_download(env, t, h, jHub, jTarget, jRemote, jLocal, forceRelay, false, 0);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileDownloadForToolsGeneration(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jRemote, jstring jLocal, jboolean forceRelay, jlong generation) {
    if (generation < 0) return (*env)->NewStringUTF(env, "ERR:scope changed");
    return jni_tools_file_download(env, t, h, jHub, jTarget, jRemote, jLocal, forceRelay, true, generation);
}

static jstring jni_tools_file_upload(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jLocal, jstring jRemote, jboolean forceRelay, bool scoped, jlong generation) {
    (void)t;
    if (!h || !jHub || !jTarget || !jLocal || !jRemote) return (*env)->NewStringUTF(env, "ERR:invalid arguments");
    const char *hub = (*env)->GetStringUTFChars(env, jHub, NULL);
    const char *target = (*env)->GetStringUTFChars(env, jTarget, NULL);
    const char *lpath = (*env)->GetStringUTFChars(env, jLocal, NULL);
    const char *rpath = (*env)->GetStringUTFChars(env, jRemote, NULL);
    if (!hub || !target || !lpath || !rpath) {
        if (hub) (*env)->ReleaseStringUTFChars(env, jHub, hub);
        if (target) (*env)->ReleaseStringUTFChars(env, jTarget, target);
        if (lpath) (*env)->ReleaseStringUTFChars(env, jLocal, lpath);
        if (rpath) (*env)->ReleaseStringUTFChars(env, jRemote, rpath);
        return (*env)->NewStringUTF(env, "ERR:out of memory");
    }
    char err[1024] = {0};
    int64_t bytes = (scoped ? qlink_client_file_upload_for_tools_generation((QlinkClient *)(uintptr_t)h, hub, target, lpath, rpath, forceRelay == JNI_TRUE, err, sizeof(err), (uint64_t)generation) : qlink_client_file_upload(
        (QlinkClient *)(uintptr_t)h, hub, target, lpath, rpath, forceRelay == JNI_TRUE, err, sizeof(err)
    ));
    (*env)->ReleaseStringUTFChars(env, jHub, hub);
    (*env)->ReleaseStringUTFChars(env, jTarget, target);
    (*env)->ReleaseStringUTFChars(env, jLocal, lpath);
    (*env)->ReleaseStringUTFChars(env, jRemote, rpath);
    char out[1100];
    if (bytes >= 0) {
        snprintf(out, sizeof(out), "OK:%lld", (long long)bytes);
    } else if (bytes == -2) {
        snprintf(out, sizeof(out), "PAUSED");
    } else {
        snprintf(out, sizeof(out), "ERR:%s", err[0] ? err : "upload failed");
    }
    return new_jstring_from_utf8(env, out);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileUpload(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jLocal, jstring jRemote, jboolean forceRelay) {
    return jni_tools_file_upload(env, t, h, jHub, jTarget, jLocal, jRemote, forceRelay, false, 0);
}
JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeFileUploadForToolsGeneration(JNIEnv *env, jobject t, jlong h, jstring jHub, jstring jTarget, jstring jLocal, jstring jRemote, jboolean forceRelay, jlong generation) {
    if (generation < 0) return (*env)->NewStringUTF(env, "ERR:scope changed");
    return jni_tools_file_upload(env, t, h, jHub, jTarget, jLocal, jRemote, forceRelay, true, generation);
}

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeFilePause(JNIEnv *env, jobject t, jlong h) {
    (void)env;
    (void)t;
    if (h) qlink_client_file_pause((QlinkClient *)(uintptr_t)h);
}
JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeToolsGeneration(JNIEnv *e, jobject t, jlong h) {
    (void)e; (void)t;
    return h ? (jlong)qlink_client_tools_generation((QlinkClient *)(uintptr_t)h) : (jlong)-1;
}
JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeFilePauseForToolsGeneration(JNIEnv *e, jobject t, jlong h, jlong generation) {
    (void)e; (void)t;
    return h && generation >= 0 ? qlink_client_file_pause_for_tools_generation((QlinkClient *)(uintptr_t)h, (uint64_t)generation) : -6;
}
JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeConnectionEpoch(JNIEnv *env, jobject self, jlong h) {
    (void)env; (void)self;
    return h ? (jlong)qlink_client_connection_epoch((QlinkClient *)(uintptr_t)h) : 0;
}

static void jni_disconnect(JNIEnv *env, jobject t, jlong h, jlong ctxPtr, bool desktop_only) {
    (void)t;
    if (h) {
        // Keep persistent event callback registered for standalone tools (Terminal / File Transfer);
        // it is explicitly released via `nativeClearEventListener` on `QlinkNative.destroy()`.
        if (desktop_only) qlink_client_disconnect_desktop((QlinkClient *)(uintptr_t)h);
        else qlink_client_disconnect((QlinkClient *)(uintptr_t)h);
    }
    if (ctxPtr != 0) {
        AndroidCallbackCtx *ctx = (AndroidCallbackCtx *)(uintptr_t)ctxPtr;
        if (ctx->listener_global) {
            (*env)->DeleteGlobalRef(env, ctx->listener_global);
        }
        free(ctx);
    }
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeDisconnect(JNIEnv *e, jobject t, jlong h, jlong ctx) {
    jni_disconnect(e, t, h, ctx, false);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeDisconnectDesktop(JNIEnv *e, jobject t, jlong h, jlong ctx) {
    jni_disconnect(e, t, h, ctx, true);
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
    if ((jDir && !dir) || (jPlatform && !plat)) {
        if (jDir && dir) (*env)->ReleaseStringUTFChars(env, jDir, dir);
        if (jPlatform && plat) (*env)->ReleaseStringUTFChars(env, jPlatform, plat);
        return -1;
    }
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
    if ((jLevel && !level) || (jPhase && !phase) || (jDomain && !domain) ||
        (jAction && !action) || (jOutcome && !outcome) || (jTraceId && !trace) ||
        (jDataJson && !data)) {
        if (jLevel && level) (*env)->ReleaseStringUTFChars(env, jLevel, level);
        if (jPhase && phase) (*env)->ReleaseStringUTFChars(env, jPhase, phase);
        if (jDomain && domain) (*env)->ReleaseStringUTFChars(env, jDomain, domain);
        if (jAction && action) (*env)->ReleaseStringUTFChars(env, jAction, action);
        if (jOutcome && outcome) (*env)->ReleaseStringUTFChars(env, jOutcome, outcome);
        if (jTraceId && trace) (*env)->ReleaseStringUTFChars(env, jTraceId, trace);
        if (jDataJson && data) (*env)->ReleaseStringUTFChars(env, jDataJson, data);
        return 0;
    }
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
    if (jNote && !note) return 0;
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
    if (!outPath) return -1;
    int32_t rc = qlink_client_export_diagnostics(
        (QlinkClient *)(uintptr_t)h, outPath, sliceOnly == JNI_TRUE
    );
    (*env)->ReleaseStringUTFChars(env, jOutPath, outPath);
    return (jint)rc;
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

JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeRecordOutput(
    JNIEnv *env, jobject t, jlong h, jint event, jlong ageNs
) {
    (void)env; (void)t;
    if (!h) return;
    if (event == 4) qlink_client_record_local_drop((QlinkClient *)(uintptr_t)h, 1);
    else if (ageNs >= 0) qlink_client_record_output((QlinkClient *)(uintptr_t)h, (uint32_t)event, (uint64_t)ageNs);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeRecordDecodePresent(
    JNIEnv *env, jobject t, jlong h, jfloat decMs, jfloat presentMs
) {
    (void)env; (void)t;
    if (h) qlink_client_record_decode_present((QlinkClient *)(uintptr_t)h, decMs, presentMs);
}

JNIEXPORT jstring JNICALL Java_io_qlink_viewer_QlinkNative_nativeSignBindPop(
    JNIEnv *env, jobject t, jlong h, jstring jAccountId
) {
    (void)t;
    if (!h || !jAccountId) return NULL;
    const char *acct = (*env)->GetStringUTFChars(env, jAccountId, NULL);
    if (!acct) return NULL;
    char buf[512];
    memset(buf, 0, sizeof(buf));
    int32_t n = qlink_client_sign_bind_pop((const QlinkClient *)(uintptr_t)h, acct, buf, sizeof(buf));
    (*env)->ReleaseStringUTFChars(env, jAccountId, acct);
    if (n <= 0) return NULL;
    return (*env)->NewStringUTF(env, buf);
}


JNIEXPORT jlong JNICALL Java_io_qlink_viewer_QlinkNative_nativeTransportAttempt(JNIEnv *e,jobject t,jlong h,jlong epoch) {
    (void)e; (void)t;
    return h && epoch > 0 ? (jlong)qlink_client_transport_attempt((QlinkClient *)(uintptr_t)h,(uint64_t)epoch) : 0;
}
JNIEXPORT jboolean JNICALL Java_io_qlink_viewer_QlinkNative_nativeRetryStartupRelay(
        JNIEnv *e, jobject t, jlong h, jlong epoch, jlong attempt) {
    (void)e; (void)t;
    if (!h || epoch <= 0 || attempt <= 0) return JNI_FALSE;
    return qlink_client_retry_startup_relay_for_transport(
        (QlinkClient *)(uintptr_t)h, (uint64_t)epoch, (uint64_t)attempt) ? JNI_TRUE : JNI_FALSE;
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeScopedIdr(JNIEnv *e,jobject t,jlong h,jlong epoch,jlong attempt) {
    (void)e; (void)t;
    if (h && epoch > 0 && attempt > 0)
        qlink_client_request_idr_for_transport((QlinkClient *)(uintptr_t)h,(uint64_t)epoch,(uint64_t)attempt);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeScopedFallback(JNIEnv *e,jobject t,jlong h,jint from,jint to,jstring reason,jlong epoch,jlong attempt) {
    (void)t;
    if (!h || !reason || epoch <= 0 || attempt <= 0) return;
    const char *r = (*e)->GetStringUTFChars(e,reason,NULL);
    if (!r) return;
    qlink_client_request_codec_fallback_for_transport((QlinkClient *)(uintptr_t)h,(uint8_t)from,(uint8_t)to,r,(uint64_t)epoch,(uint64_t)attempt);
    (*e)->ReleaseStringUTFChars(e,reason,r);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeScopedOutput(JNIEnv *e,jobject t,jlong h,jint event,jlong age,jlong epoch,jlong attempt) {
    (void)e; (void)t;
    if (!h || epoch <= 0 || attempt <= 0) return;
    if (event == 4) qlink_client_record_local_drop_for_transport((QlinkClient *)(uintptr_t)h,1,(uint64_t)epoch,(uint64_t)attempt);
    else if (age >= 0) qlink_client_record_output_for_transport((QlinkClient *)(uintptr_t)h,(uint32_t)event,(uint64_t)age,(uint64_t)epoch,(uint64_t)attempt);
}
JNIEXPORT void JNICALL Java_io_qlink_viewer_QlinkNative_nativeScopedTiming(JNIEnv *e,jobject t,jlong h,jfloat dec,jfloat present,jlong epoch,jlong attempt) {
    (void)e; (void)t;
    if (h && epoch > 0 && attempt > 0)
        qlink_client_record_decode_present_for_transport((QlinkClient *)(uintptr_t)h,dec,present,(uint64_t)epoch,(uint64_t)attempt);
}

JNIEXPORT jint JNICALL Java_io_qlink_viewer_QlinkNative_nativeSubmitAssistCodeForTransport(JNIEnv *e,jobject t,jlong h,jstring code,jlong epoch,jlong attempt,jlong challenge) {
    (void)t;
    if (!h || !code || epoch <= 0 || attempt <= 0 || challenge <= 0) return 1;
    const char *utf = (*e)->GetStringUTFChars(e,code,NULL);
    if (!utf) return -1;
    int32_t rc = qlink_client_submit_assist_code_for_transport((QlinkClient *)(uintptr_t)h,utf,(uint64_t)epoch,(uint64_t)attempt,(uint64_t)challenge);
    (*e)->ReleaseStringUTFChars(e,code,utf);
    return rc;
}
