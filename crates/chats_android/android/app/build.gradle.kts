plugins {
    id("com.android.application")
}

android {
    namespace = "mycelium.chats"
    compileSdk = 36
    buildToolsVersion = "36.0.0"

    defaultConfig {
        applicationId = "mycelium.chats"
        minSdk = 26
        targetSdk = 35
        val version = providers.gradleProperty("runtimeVersion").get()
        val (major, minor, patch) = version.split(".").map(String::toInt)
        versionCode = maxOf(1, major * 1_000_000 + minor * 1_000 + patch)
        versionName = version
    }

    val key = providers.environmentVariable("CHATS_KEY").map(::File).orNull
    signingConfigs.create("published") {
        if (key != null) {
            val password = key.resolve("password").readText().trim()
            storeFile = key.resolve("chats.p12")
            storePassword = password
            keyAlias = "chats"
            keyPassword = password
        }
    }

    buildTypes {
        debug { ndk { abiFilters += "x86_64" } }
        release {
            ndk { abiFilters += "arm64-v8a" }
            signingConfig = signingConfigs.getByName("published")
        }
    }

    sourceSets.getByName("main") {
        kotlin.directories.add("../../../gpui_android/kotlin")
    }
}

dependencies {
    implementation("androidx.games:games-activity:4.4.0")
    implementation("androidx.appcompat:appcompat:1.8.0")
    implementation("androidx.camera:camera-camera2:1.7.0")
    implementation("androidx.camera:camera-lifecycle:1.7.0")
    implementation("androidx.camera:camera-view:1.7.0")
}
