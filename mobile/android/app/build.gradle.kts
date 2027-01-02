plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val releaseKeystorePath = System.getenv("QLINK_ANDROID_KEYSTORE_PATH")?.trim().orEmpty()
val releaseKeystore = releaseKeystorePath.takeIf { it.isNotEmpty() }?.let { file(it) }
val releaseStorePassword = System.getenv("QLINK_ANDROID_KEYSTORE_PASSWORD").orEmpty()
val releaseKeyAlias = System.getenv("QLINK_ANDROID_KEY_ALIAS").orEmpty().ifBlank { "qlink" }
val releaseKeyPassword = System.getenv("QLINK_ANDROID_KEY_PASSWORD").orEmpty().ifBlank { releaseStorePassword }
val persistentSigningConfigured = releaseKeystore?.isFile == true && releaseStorePassword.isNotBlank()

android {
    namespace = "io.qlink.viewer"
    compileSdk = 35

    defaultConfig {
        applicationId = "io.qlink.viewer"
        minSdk = 26
        targetSdk = 35
        versionCode = 23300
        versionName = "2.3.3"
        val updateRootPubkey = System.getenv("QLINK_UPDATE_ROOT_PUBKEY")
            ?.trim()
            ?.takeIf { it.isNotEmpty() }
            ?: "a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13"
        manifestPlaceholders["qlinkUpdateRootPubkey"] = updateRootPubkey
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    signingConfigs {
        create("release") {
            if (persistentSigningConfigured) {
                storeFile = releaseKeystore
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Signing is selected by the channel below. No global debug fallback.
        }
    }

    packaging {
        jniLibs {
            // Keep .so uncompressed and 16KB page-aligned for Android 15/16 devices
            useLegacyPackaging = false
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    flavorDimensions += "channel"
    productFlavors {
        create("prod") {
            dimension = "channel"
            signingConfig = signingConfigs.getByName("release")
            resValue("string", "app_name", "Qlink 远程")
            buildConfigField("Boolean", "IS_DEV_CHANNEL", "false")
            buildConfigField("String", "QLINK_CHANNEL", "\"prod\"")
        }
        create("dev") {
            dimension = "channel"
            // Keep previous dev/lab signing behavior; only isolated packages allow debug fallback.
            signingConfig = signingConfigs.getByName(if (persistentSigningConfigured) "release" else "debug")
            applicationIdSuffix = ".dev"
            versionCode = 23300
            versionName = "2.3.3"
            versionNameSuffix = "-dev"
            resValue("string", "app_name", "Qlink Dev")
            buildConfigField("Boolean", "IS_DEV_CHANNEL", "true")
            buildConfigField("String", "QLINK_CHANNEL", "\"dev\"")
        }
        create("lab") {
            dimension = "channel"
            // Keep previous dev/lab signing behavior; only isolated packages allow debug fallback.
            signingConfig = signingConfigs.getByName(if (persistentSigningConfigured) "release" else "debug")
            applicationIdSuffix = ".lab"
            versionNameSuffix = "-lab"
            resValue("string", "app_name", "Qlink Lab")
            buildConfigField("Boolean", "IS_DEV_CHANNEL", "true")
            buildConfigField("String", "QLINK_CHANNEL", "\"lab\"")
        }
    }

    sourceSets {
        getByName("dev") {
            java.srcDir("src/devShared/java")
        }
        getByName("lab") {
            java.srcDir("src/devShared/java")
        }
    }

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

// Fail closed for packaging tasks, while still allowing keyless prod unit tests.
val requireProdReleaseSigning by tasks.registering {
    doLast {
        check(persistentSigningConfigured) {
            "Production Android release requires the persistent signing keystore and store password; use the isolated dev or lab channel for testing."
        }
    }
}
tasks.configureEach {
    if (name in setOf("assembleProdRelease", "packageProdRelease", "packageProdReleaseBundle", "bundleProdRelease", "signProdReleaseBundle")) {
        dependsOn(requireProdReleaseSigning)
    }
}

dependencies {
    testImplementation("junit:junit:4.13.2")
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")

    // Pure-local CameraX + ZXing QR scanner (works on mainland China Android phones without GMS!)
    implementation("androidx.camera:camera-core:1.4.1")
    implementation("androidx.camera:camera-camera2:1.4.1")
    implementation("androidx.camera:camera-lifecycle:1.4.1")
    implementation("androidx.camera:camera-view:1.4.1")
    implementation("com.google.zxing:core:3.5.3")
}
