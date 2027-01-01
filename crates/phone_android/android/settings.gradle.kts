pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "phone-android"
include(":phone")
for (app in listOf("chats", "workspaces")) {
    include(":$app")
    project(":$app").projectDir = file("../../${app}_android/android")
}
