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
        versionCode = 22502
        versionName = "2.2.5-rc2"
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
            // Use persistent release keystore when configured so in-app APK updates overwrite cleanly;
            // otherwise fall back to debug key so local/CI builds remain immediately installable.
            val relCfg = signingConfigs.getByName("release")
            signingConfig = if (relCfg.storeFile != null) relCfg else signingConfigs.getByName("debug")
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
            versionCode = 22400
            versionName = "2.2.4"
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
