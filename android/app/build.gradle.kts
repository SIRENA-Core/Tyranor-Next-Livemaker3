plugins { id("com.android.application") }

android {
    namespace = "com.tyranor.next.livemaker"
    compileSdk = 36
    buildToolsVersion = (findProperty("livemakerBuildTools") as String?) ?: "36.1.0"

    defaultConfig {
        applicationId = "com.tyranor.next.livemaker"
        minSdk = 30
        targetSdk = 36
        versionCode = ((findProperty("livemakerVersionCode") as String?)?.toIntOrNull()) ?: 1
        versionName = (findProperty("livemakerVersionName") as String?) ?: "0.1.0"
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }
}

val verifyNative = tasks.register("verifyNative") {
    doLast {
        val requireAll = (findProperty("requireAllAbis") as String?)?.toBoolean() ?: false
        val requiredAbis = if (requireAll) listOf("arm64-v8a", "x86_64") else listOf("arm64-v8a")
        for (abi in requiredAbis) {
            check(file("src/main/jniLibs/$abi/liblivemaker_android.so").isFile) {
                "Missing $abi/liblivemaker_android.so; run tools/build-android.ps1 first"
            }
        }
    }
}

tasks.named("preBuild") { dependsOn(verifyNative) }
