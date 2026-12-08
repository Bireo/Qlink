plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "io.qlink.viewer"
    compileSdk = 35

    defaultConfig {
        applicationId = "io.qlink.viewer"
        minSdk = 26
        targetSdk = 35
        versionCode = 21000
        versionName = "2.1.0"
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    signingConfigs {
        create("release") {
            val ksPath = System.getenv("QLINK_ANDROID_KEYSTORE_PATH")?.trim().orEmpty()
            if (ksPath.isNotEmpty() && file(ksPath).exists()) {
                storeFile = file(ksPath)
                storePassword = System.getenv("QLINK_ANDROID_KEYSTORE_PASSWORD") ?: ""
                keyAlias = System.getenv("QLINK_ANDROID_KEY_ALIAS") ?: "qlink"
                keyPassword = System.getenv("QLINK_ANDROID_KEY_PASSWORD") ?: storePassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // SEC-10: Never silently fall back to debug keystore for prodRelease builds.
            val relCfg = signingConfigs.getByName("release")
            val wantsProdRelease = gradle.startParameter.taskNames.any {
                it.contains("ProdRelease", ignoreCase = true) && !it.contains("Test", ignoreCase = true)
            }
            if (relCfg.storeFile != null) {
                signingConfig = relCfg
            } else if (wantsProdRelease) {
                throw org.gradle.api.GradleException(
                    "SEC-10: Missing QLINK_ANDROID_KEYSTORE_PATH for prodRelease build; refusing debug signing fallback."
                )
            } else {
                signingConfig = signingConfigs.getByName("debug")
            }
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
            resValue("string", "app_name", "Qlink 远程")
            buildConfigField("Boolean", "IS_DEV_CHANNEL", "false")
            buildConfigField("String", "QLINK_CHANNEL", "\"prod\"")
        }
        create("dev") {
            dimension = "channel"
            applicationIdSuffix = ".dev"
            versionCode = 21300
            versionName = "2.1.3"
            versionNameSuffix = "-dev"
            resValue("string", "app_name", "Qlink Dev")
            buildConfigField("Boolean", "IS_DEV_CHANNEL", "true")
            buildConfigField("String", "QLINK_CHANNEL", "\"dev\"")
        }
        create("lab") {
            dimension = "channel"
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

dependencies {
    testImplementation("junit:junit:4.13.2")
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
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
