#ifndef QLINK_JNI_THREAD_H
#define QLINK_JNI_THREAD_H

#include <jni.h>
#include <pthread.h>

/* One key per library, one attachment per native worker. The VM owns
 * Java-originated threads and the caller owns any nested attachment. */
static pthread_once_t g_tls_once = PTHREAD_ONCE_INIT;
static pthread_key_t g_jni_detach_key;
static int g_jni_detach_key_ready;

static void detach_jni_thread(void *vm_ptr) {
    JavaVM *vm = (JavaVM *)vm_ptr;
    if (vm) (*vm)->DetachCurrentThread(vm);
}

static void init_jni_tls_key(void) {
    g_jni_detach_key_ready = pthread_key_create(&g_jni_detach_key, detach_jni_thread) == 0;
}

/* On a thread-local storage failure keep delivering this callback, then
 * detach synchronously. Never use an uninitialized key or detach a thread
 * previously attached by someone else. */
static JNIEnv *attach_env_cached(JavaVM *vm, JavaVM **detach_after) {
    *detach_after = NULL;
    if (!vm) return NULL;
    void *current = NULL;
    jint rc = (*vm)->GetEnv(vm, &current, JNI_VERSION_1_6);
    if (rc == JNI_OK) return current;
    if (rc != JNI_EDETACHED) return NULL;

#ifdef __ANDROID__
    JNIEnv *attached = NULL;
#else
    void *attached = NULL;
#endif
    if ((*vm)->AttachCurrentThread(vm, &attached, NULL) != JNI_OK) return NULL;
    if (!attached) {
        detach_jni_thread(vm);
        return NULL;
    }
    if (pthread_once(&g_tls_once, init_jni_tls_key) != 0 ||
        !g_jni_detach_key_ready || pthread_setspecific(g_jni_detach_key, vm) != 0) {
        *detach_after = vm;
    }
    return attached;
}

#endif
