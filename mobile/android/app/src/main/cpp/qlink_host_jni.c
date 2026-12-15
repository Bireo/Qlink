#include <jni.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include "qlink_mobile_host.h"

typedef struct {
    JavaVM *vm;
    jobject listener_global;
    jmethodID on_host_state_mid;
    jmethodID on_incoming_request_mid;
    jmethodID on_session_event_mid;
    jmethodID on_touch_json_mid;
    jmethodID on_text_input_mid;
    jmethodID on_mobile_action_mid;
    jmethodID on_annotation_json_mid;
    jmethodID on_clipboard_mid;
    jmethodID on_viewer_audio_pcm_mid;
    jmethodID on_encoder_config_mid;
} AndroidHostCbCtx;

static pthread_once_t g_host_tls_once = PTHREAD_ONCE_INIT;
static pthread_key_t g_host_jni_detach_key;

static void host_detach_jni_thread(void *vm_ptr) {
    JavaVM *vm = (JavaVM *)vm_ptr;
    if (vm) {
        (*vm)->DetachCurrentThread(vm);
    }
}

static void host_init_jni_tls_key(void) {
    pthread_key_create(&g_host_jni_detach_key, host_detach_jni_thread);
}

static JNIEnv *host_attach_env(JavaVM *vm) {
    JNIEnv *env = NULL;
    if (!vm) return NULL;
    jint rc = (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6);
    if (rc == JNI_OK) return env;
    if (rc == JNI_EDETACHED) {
        pthread_once(&g_host_tls_once, host_init_jni_tls_key);
        if ((*vm)->AttachCurrentThread(vm, &env, NULL) == 0) {
            pthread_setspecific(g_host_jni_detach_key, vm);
            return env;
        }
    }
    return NULL;
}

static void host_clear_exc(JNIEnv *env) {
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionClear(env);
    }
}

static void h_on_state(void *ud, int32_t code, const char *detail) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_host_state_mid) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring jd = (*env)->NewStringUTF(env, detail ? detail : "");
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_host_state_mid, code, jd);
    host_clear_exc(env);
    if (jd) (*env)->DeleteLocalRef(env, jd);
}

static void h_on_incoming(void *ud, const char *sid, const char *vname, const char *vplat, bool same_acc) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_incoming_request_mid) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring jsid = (*env)->NewStringUTF(env, sid ? sid : "");
    jstring jname = (*env)->NewStringUTF(env, vname ? vname : "");
    jstring jplat = (*env)->NewStringUTF(env, vplat ? vplat : "");
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_incoming_request_mid, jsid, jname, jplat, (jboolean)same_acc);
    host_clear_exc(env);
    if (jsid) (*env)->DeleteLocalRef(env, jsid);
    if (jname) (*env)->DeleteLocalRef(env, jname);
    if (jplat) (*env)->DeleteLocalRef(env, jplat);
}

static void h_on_session_event(void *ud, const char *json) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_session_event_mid || !json) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring j = (*env)->NewStringUTF(env, json);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_session_event_mid, j);
    host_clear_exc(env);
    if (j) (*env)->DeleteLocalRef(env, j);
}

static void h_on_touch_json(void *ud, const char *json) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_touch_json_mid || !json) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring j = (*env)->NewStringUTF(env, json);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_touch_json_mid, j);
    host_clear_exc(env);
    if (j) (*env)->DeleteLocalRef(env, j);
}

static void h_on_text_input(void *ud, const char *txt) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_text_input_mid || !txt) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring j = (*env)->NewStringUTF(env, txt);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_text_input_mid, j);
    host_clear_exc(env);
    if (j) (*env)->DeleteLocalRef(env, j);
}

static void h_on_mobile_action(void *ud, const char *act, bool enabled) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_mobile_action_mid || !act) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring j = (*env)->NewStringUTF(env, act);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_mobile_action_mid, j, (jboolean)enabled);
    host_clear_exc(env);
    if (j) (*env)->DeleteLocalRef(env, j);
}

static void h_on_annotation_json(void *ud, const char *json) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_annotation_json_mid || !json) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring j = (*env)->NewStringUTF(env, json);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_annotation_json_mid, j);
    host_clear_exc(env);
    if (j) (*env)->DeleteLocalRef(env, j);
}

static void h_on_clipboard(void *ud, const char *txt) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_clipboard_mid || !txt) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jstring j = (*env)->NewStringUTF(env, txt);
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_clipboard_mid, j);
    host_clear_exc(env);
    if (j) (*env)->DeleteLocalRef(env, j);
}

static void h_on_viewer_audio(void *ud, uint32_t sr, uint16_t ch, const int16_t *pcm, size_t count) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_viewer_audio_pcm_mid || !pcm || count == 0) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    jshortArray arr = (*env)->NewShortArray(env, (jsize)count);
    if (arr) {
        (*env)->SetShortArrayRegion(env, arr, 0, (jsize)count, (const jshort *)pcm);
        (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_viewer_audio_pcm_mid, (jint)sr, (jint)ch, arr);
        host_clear_exc(env);
        (*env)->DeleteLocalRef(env, arr);
    }
}

static void h_on_encoder_config(void *ud, uint32_t bitrate_kbps, uint32_t fps, bool req_idr) {
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)ud;
    if (!ctx || !ctx->listener_global || !ctx->on_encoder_config_mid) return;
    JNIEnv *env = host_attach_env(ctx->vm);
    if (!env) return;
    (*env)->CallVoidMethod(env, ctx->listener_global, ctx->on_encoder_config_mid,
        (jint)bitrate_kbps, (jint)fps, (jboolean)req_idr);
    host_clear_exc(env);
}

JNIEXPORT jlong JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeCreate(
    JNIEnv *env, jclass clazz, jstring identityPath, jstring platform
) {
    (void)clazz;
    const char *c_path = identityPath ? (*env)->GetStringUTFChars(env, identityPath, NULL) : NULL;
    const char *c_plat = platform ? (*env)->GetStringUTFChars(env, platform, NULL) : "android";
    QlinkHost *h = qlink_host_create(c_path, c_plat);
    if (c_path) (*env)->ReleaseStringUTFChars(env, identityPath, c_path);
    if (platform && c_plat) (*env)->ReleaseStringUTFChars(env, platform, c_plat);
    return (jlong)(uintptr_t)h;
}

JNIEXPORT jstring JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeDeviceId(JNIEnv *env, jclass clazz, jlong handle) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    char buf[128] = {0};
    if (!h || qlink_host_device_id(h, buf, sizeof(buf)) < 0) {
        return (*env)->NewStringUTF(env, "");
    }
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeSetAssistCode(
    JNIEnv *env, jclass clazz, jlong handle, jstring code
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h) return;
    const char *c_code = code ? (*env)->GetStringUTFChars(env, code, NULL) : NULL;
    qlink_host_set_assist_code(h, c_code);
    if (c_code) (*env)->ReleaseStringUTFChars(env, code, c_code);
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeSetSameAccountAutoApprove(
    JNIEnv *env, jclass clazz, jlong handle, jboolean allow
) {
    (void)env; (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (h) qlink_host_set_same_account_auto_approve(h, allow == JNI_TRUE);
}

JNIEXPORT jlong JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeStart(
    JNIEnv *env, jclass clazz, jlong handle, jstring hubWsUrl, jstring deviceName,
    jint capsMask, jobject listener
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h || !hubWsUrl || !listener) return 0;

    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)calloc(1, sizeof(AndroidHostCbCtx));
    if (!ctx) return 0;
    (*env)->GetJavaVM(env, &ctx->vm);
    ctx->listener_global = (*env)->NewGlobalRef(env, listener);
    jclass cls = (*env)->GetObjectClass(env, listener);
    ctx->on_host_state_mid = (*env)->GetMethodID(env, cls, "onHostState", "(ILjava/lang/String;)V");
    ctx->on_incoming_request_mid = (*env)->GetMethodID(env, cls, "onIncomingRequest", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)V");
    ctx->on_session_event_mid = (*env)->GetMethodID(env, cls, "onSessionEvent", "(Ljava/lang/String;)V");
    ctx->on_touch_json_mid = (*env)->GetMethodID(env, cls, "onTouchJson", "(Ljava/lang/String;)V");
    ctx->on_text_input_mid = (*env)->GetMethodID(env, cls, "onTextInput", "(Ljava/lang/String;)V");
    ctx->on_mobile_action_mid = (*env)->GetMethodID(env, cls, "onMobileAction", "(Ljava/lang/String;Z)V");
    ctx->on_annotation_json_mid = (*env)->GetMethodID(env, cls, "onAnnotationJson", "(Ljava/lang/String;)V");
    ctx->on_clipboard_mid = (*env)->GetMethodID(env, cls, "onClipboard", "(Ljava/lang/String;)V");
    ctx->on_viewer_audio_pcm_mid = (*env)->GetMethodID(env, cls, "onViewerAudioPcm", "(II[S)V");
    ctx->on_encoder_config_mid = (*env)->GetMethodID(env, cls, "onEncoderConfig", "(IIZ)V");
    host_clear_exc(env);
    (*env)->DeleteLocalRef(env, cls);

    const char *c_hub = (*env)->GetStringUTFChars(env, hubWsUrl, NULL);
    const char *c_name = deviceName ? (*env)->GetStringUTFChars(env, deviceName, NULL) : "Qlink Android";

    QlinkHostCallbacks cbs;
    memset(&cbs, 0, sizeof(cbs));
    cbs.user_data = ctx;
    cbs.on_host_state = h_on_state;
    cbs.on_incoming_request = h_on_incoming;
    cbs.on_session_event = h_on_session_event;
    cbs.on_touch_json = h_on_touch_json;
    cbs.on_text_input = h_on_text_input;
    cbs.on_mobile_action = h_on_mobile_action;
    cbs.on_annotation_json = h_on_annotation_json;
    cbs.on_clipboard = h_on_clipboard;
    cbs.on_viewer_audio_pcm = h_on_viewer_audio;
    cbs.on_encoder_config = h_on_encoder_config;

    int32_t rc = qlink_host_start(h, c_hub, c_name, (uint32_t)capsMask, cbs);
    (*env)->ReleaseStringUTFChars(env, hubWsUrl, c_hub);
    if (deviceName && c_name) (*env)->ReleaseStringUTFChars(env, deviceName, c_name);

    if (rc != 0) {
        if (ctx->listener_global) (*env)->DeleteGlobalRef(env, ctx->listener_global);
        free(ctx);
        return 0;
    }
    return (jlong)(uintptr_t)ctx;
}

JNIEXPORT jint JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeRespondRequest(
    JNIEnv *env, jclass clazz, jlong handle, jstring sessionId, jboolean accept, jint grantedRole
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h || !sessionId) return -1;
    const char *c_sid = (*env)->GetStringUTFChars(env, sessionId, NULL);
    int32_t rc = qlink_host_respond_request(h, c_sid, accept == JNI_TRUE, grantedRole);
    (*env)->ReleaseStringUTFChars(env, sessionId, c_sid);
    return rc;
}

JNIEXPORT jint JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativePushVideoNalu(
    JNIEnv *env, jclass clazz, jlong handle, jint codec, jboolean keyframe,
    jint rtpTs90k, jint rotationDeg, jbyteArray data, jint length
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h || !data || length <= 0) return -1;
    jbyte *ptr = (*env)->GetByteArrayElements(env, data, NULL);
    if (!ptr) return -2;
    int32_t rc = qlink_host_push_video_nalu(
        h, (uint8_t)codec, keyframe == JNI_TRUE, (uint32_t)rtpTs90k,
        (uint32_t)rotationDeg, (const uint8_t *)ptr, (size_t)length
    );
    (*env)->ReleaseByteArrayElements(env, data, ptr, JNI_ABORT);
    return rc;
}

JNIEXPORT jint JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativePushAudioPcm(
    JNIEnv *env, jclass clazz, jlong handle, jint sampleRate, jint channels,
    jshortArray pcm, jint sampleCount
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h || !pcm || sampleCount <= 0) return -1;
    jshort *ptr = (*env)->GetShortArrayElements(env, pcm, NULL);
    if (!ptr) return -2;
    int32_t rc = qlink_host_push_audio_pcm(
        h, (uint32_t)sampleRate, (uint16_t)channels, (const int16_t *)ptr, (size_t)sampleCount
    );
    (*env)->ReleaseShortArrayElements(env, pcm, ptr, JNI_ABORT);
    return rc;
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeSendClipboard(
    JNIEnv *env, jclass clazz, jlong handle, jstring text
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h || !text) return;
    const char *c_txt = (*env)->GetStringUTFChars(env, text, NULL);
    qlink_host_send_clipboard(h, c_txt);
    (*env)->ReleaseStringUTFChars(env, text, c_txt);
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeUpdateStatus(
    JNIEnv *env, jclass clazz, jlong handle, jint width, jint height, jint fps,
    jint bitrateKbps, jint rotationDeg, jboolean privacyPaused, jboolean secureBlocked, jint capsMask
) {
    (void)env; (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h) return;
    qlink_host_update_status(
        h, (uint32_t)width, (uint32_t)height, (uint32_t)fps, (uint32_t)bitrateKbps,
        (uint32_t)rotationDeg, privacyPaused == JNI_TRUE, secureBlocked == JNI_TRUE, (uint32_t)capsMask
    );
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeKickSession(
    JNIEnv *env, jclass clazz, jlong handle, jstring sessionId
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (!h) return;
    const char *c_sid = sessionId ? (*env)->GetStringUTFChars(env, sessionId, NULL) : NULL;
    qlink_host_kick_session(h, c_sid);
    if (c_sid) (*env)->ReleaseStringUTFChars(env, sessionId, c_sid);
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeStop(
    JNIEnv *env, jclass clazz, jlong handle, jlong cbCtxPtr
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (h) qlink_host_stop(h);
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)(uintptr_t)cbCtxPtr;
    if (ctx) {
        if (ctx->listener_global) (*env)->DeleteGlobalRef(env, ctx->listener_global);
        free(ctx);
    }
}

JNIEXPORT void JNICALL
Java_io_qlink_viewer_host_QlinkHostNative_nativeDestroy(
    JNIEnv *env, jclass clazz, jlong handle, jlong cbCtxPtr
) {
    (void)clazz;
    QlinkHost *h = (QlinkHost *)(uintptr_t)handle;
    if (h) qlink_host_destroy(h);
    AndroidHostCbCtx *ctx = (AndroidHostCbCtx *)(uintptr_t)cbCtxPtr;
    if (ctx) {
        if (ctx->listener_global) (*env)->DeleteGlobalRef(env, ctx->listener_global);
        free(ctx);
    }
}
