cmake_minimum_required(VERSION 3.22.1)
project("qlink_jni" C)

add_library(qlink_mobile_ffi STATIC IMPORTED)
set_target_properties(qlink_mobile_ffi PROPERTIES
    IMPORTED_LOCATION "${CMAKE_SOURCE_DIR}/libs/${ANDROID_ABI}/libqlink_mobile_ffi.a"
)

add_library(qlink_jni SHARED qlink_jni.c qlink_host_jni.c)
target_include_directories(qlink_jni PRIVATE
    "${CMAKE_SOURCE_DIR}"
    "${CMAKE_SOURCE_DIR}/../../../../../../crates/qlink-mobile-ffi/include"
)

# 16KB ELF PT_LOAD alignment for Android 15/16+ devices + strip unused Rust sections
target_link_options(qlink_jni PRIVATE
    "-Wl,-z,max-page-size=16384"
    "-Wl,-z,common-page-size=16384"
    "-Wl,--gc-sections"
)

target_link_libraries(qlink_jni
    qlink_mobile_ffi
    android
    log
    dl
    m
    c
)
