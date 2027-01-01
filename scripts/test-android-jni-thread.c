/* Run each mode in a fresh process so pthread_once has its real semantics.
 * Simulate only the VM and the requested error. Success uses a real worker,
 * thread-local storage and a pthread destructor. */
#include <stdlib.h>
#include <errno.h>
#include <jni.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>

/* Keep checks and invocations active even under -DNDEBUG. */
#define REQUIRE(condition) do { \
    if (!(condition)) { \
        fprintf(stderr, "failed at %d: %s\n", __LINE__, #condition); \
        abort(); \
    } \
} while (0)

static const char *mode;
static int attached, attaches, detaches, creates, registrations;
static JNIEnv worker_env;

static int checked_key_create(pthread_key_t *key, void (*destructor)(void *)) {
    creates++;
    if (!strcmp(mode, "key-error")) return EAGAIN;
    return pthread_key_create(key, destructor);
}

static int checked_set(pthread_key_t key, const void *value) {
    registrations++;
    if (!strcmp(mode, "register-error")) return ENOMEM;
    return pthread_setspecific(key, value);
}

#define pthread_key_create checked_key_create
#define pthread_setspecific checked_set
#include "../mobile/android/app/src/main/cpp/qlink_jni_thread.h"
#undef pthread_setspecific
#undef pthread_key_create

static jint JNICALL get_env(JavaVM *vm, void **env, jint version) {
    (void)vm;
    REQUIRE(version == JNI_VERSION_1_6);
    if (!strcmp(mode, "version-error")) return JNI_EVERSION;
    *env = attached ? &worker_env : NULL;
    return attached ? JNI_OK : JNI_EDETACHED;
}

static jint JNICALL attach(JavaVM *vm, void **env, void *args) {
    (void)vm;
    REQUIRE(!attached && !args);
    attaches++;
    if (!strcmp(mode, "attach-error")) return JNI_ERR;
    attached = 1;
    *env = &worker_env;
    return JNI_OK;
}

static jint JNICALL detach(JavaVM *vm) {
    (void)vm;
    REQUIRE(attached);
    attached = 0;
    detaches++;
    return JNI_OK;
}

static const struct JNIInvokeInterface_ functions = {
    .GetEnv = get_env,
    .AttachCurrentThread = attach,
    .DetachCurrentThread = detach,
};
static JavaVM vm = &functions;

static void *worker(void *arg) {
    (void)arg;
    JavaVM *after = &vm;
    REQUIRE(!attach_env_cached(NULL, &after) && !after);
    if (!strcmp(mode, "version-error") || !strcmp(mode, "attach-error")) {
        REQUIRE(!attach_env_cached(&vm, &after) && !after);
        return NULL;
    }
    for (int i = 0; i < 16; i++) {
        REQUIRE(attach_env_cached(&vm, &after) == &worker_env);
        JavaVM *inner = &vm;
        REQUIRE(attach_env_cached(&vm, &inner) == &worker_env);
        REQUIRE(!inner && attached);
        detach_jni_thread(inner);
        REQUIRE(attached);
        detach_jni_thread(after);
    }
    return NULL;
}

int main(int argc, char **argv) {
    REQUIRE(argc == 2);
    mode = argv[1];
    REQUIRE(!strcmp(mode, "cached") || !strcmp(mode, "managed") ||
            !strcmp(mode, "key-error") || !strcmp(mode, "register-error") ||
            !strcmp(mode, "version-error") || !strcmp(mode, "attach-error"));
    attached = !strcmp(mode, "managed");
    pthread_t thread;
    int rc = pthread_create(&thread, NULL, worker, NULL);
    REQUIRE(rc == 0);
    rc = pthread_join(thread, NULL);
    REQUIRE(rc == 0);
    if (!strcmp(mode, "cached")) {
        REQUIRE(creates == 1 && registrations == 1 && attaches == 1 && detaches == 1 && !attached);
    } else if (!strcmp(mode, "key-error") || !strcmp(mode, "register-error")) {
        REQUIRE(creates == 1 && attaches == 16 && detaches == 16 && !attached);
        REQUIRE(registrations == (!strcmp(mode, "key-error") ? 0 : 16));
    } else {
        REQUIRE(!creates && !registrations && !detaches);
        REQUIRE(attached == !strcmp(mode, "managed"));
        REQUIRE(attaches == !strcmp(mode, "attach-error"));
    }
    printf("JNI attachment %s passed\n", mode);
    return 0;
}
