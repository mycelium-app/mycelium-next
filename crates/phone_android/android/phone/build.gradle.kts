plugins {
    id("com.android.library")
}

android {
    namespace = "mycelium.phone"
    compileSdk = 36
    buildToolsVersion = "36.0.0"
    defaultConfig.minSdk = 26

    sourceSets.getByName("main") {
        kotlin.directories.add("../../../gpui_android/kotlin")
    }
}

dependencies {
    api("androidx.games:games-activity:4.4.0")
    api("androidx.appcompat:appcompat:1.8.0")
    implementation("androidx.camera:camera-camera2:1.7.0")
    implementation("androidx.camera:camera-lifecycle:1.7.0")
    implementation("androidx.camera:camera-view:1.7.0")
}
