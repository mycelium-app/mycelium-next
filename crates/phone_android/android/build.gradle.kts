import com.android.build.api.dsl.ApplicationExtension

plugins {
    id("com.android.application") version "9.5.3" apply false
    id("com.android.library") version "9.5.3" apply false
}

subprojects {
    plugins.withId("com.android.application") {
        dependencies.add("implementation", project(":phone"))
        extensions.configure<ApplicationExtension> {
            compileSdk = 36
            buildToolsVersion = "36.0.0"

            defaultConfig {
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
                getByName("debug") { ndk { abiFilters += "x86_64" } }
                getByName("release") {
                    ndk { abiFilters += "arm64-v8a" }
                    signingConfig = signingConfigs.getByName("published")
                }
            }
        }
    }
}
