---
name: android-signing
description: "Use when preparing or fixing Android release signing, keystores, Play App Signing, AAB builds, version codes, target API requirements, Google Play uploads or 'signed with the wrong key' errors."
---

# Android signing and Play distribution

These need explicit approval for the exact action: creating, replacing or resetting keys, uploading
to any track, changing a rollout, publishing. Local builds and checks do not.

## Three keys

| Key | Held by | If lost |
|---|---|---|
| Debug | Each machine | Nothing; regenerate |
| Upload | The team | The account owner requests a reset in Play Console |
| App signing | Google, with Play App Signing | Without Play App Signing, the app can never be updated |

API providers (Maps, Google sign-in, App Links, Firebase) check the certificate users receive. That
is the **app signing** certificate from Play Console, not the upload one. "Works locally, fails from
Play" is usually this: register both fingerprints.

## Read first

`applicationId` (permanent after the first release), flavors, `signingConfigs`, `versionCode`, who
manages keys (Gradle, EAS, CI), and which tracks exist.

## Gradle

Read secrets from the environment or an ignored properties file, and fail when they are missing in a
release build. Never fall back to the debug key.

```kotlin
val releaseStore = providers.environmentVariable("RELEASE_KEYSTORE")
android {
    signingConfigs {
        create("release") {
            if (releaseStore.isPresent) {
                storeFile = file(releaseStore.get())
                storePassword = providers.environmentVariable("RELEASE_STORE_PASSWORD").get()
                keyAlias = providers.environmentVariable("RELEASE_KEY_ALIAS").get()
                keyPassword = providers.environmentVariable("RELEASE_KEY_PASSWORD").get()
            }
        }
    }
    buildTypes {
        release { signingConfig = signingConfigs.getByName("release") }
    }
}
tasks.matching { it.name.matches(Regex("package.*Release(Bundle)?")) }.configureEach {
    val hasKeystore = releaseStore.isPresent
    doFirst { check(hasKeystore) { "RELEASE_KEYSTORE is not set" } }
}
```

New React Native projects set `buildTypes.release.signingConfig` to the debug key: replace that
line. Run a release build once without the variables and confirm that it fails.

## Before an upload

- `versionCode` is higher than every earlier upload on any track.
- Requirements change yearly: check developer.android.com/google/play/requirements/target-sdk. In
  December 2026, new phone apps and updates must target API 36 or higher; Wear OS, TV, Automotive
  and XR differ.
- Apps targeting API 35 or higher must support 16 KB pages on 64-bit devices. From 1 February 2027
  updates without it cannot be released. See `native-android` for the check.
- R8 is on; `mapping.txt` and native symbols are kept and uploaded.
- Data safety form, permissions declarations and foreground service types match the code.

## Verify

```sh
./gradlew :app:bundleRelease
cd app/build/outputs/bundle/release
jarsigner -verify app-release.aab                    # must print "jar verified."; an unsigned bundle also exits 0
keytool -printcert -jarfile app-release.aab          # compare SHA-256 with the upload certificate in Play Console
bundletool build-apks --bundle=app-release.aab --output=app.apks --mode=universal
bundletool dump manifest --bundle=app-release.aab | grep -E "package=|versionCode|targetSdkVersion|debuggable"
apksigner verify --print-certs ../../apk/release/app-release.apk    # for APKs, after assembleRelease
```

The certificate must not be `CN=Android Debug`. Install from the bundle and test the release build.
Upload to internal testing first, then use a staged production rollout with a halt condition.

## Secrets

Keep keystores, passwords and service-account JSON in the secret store, with an offline backup of
the upload key. Give the Play service account only the permissions it needs. If one was committed,
treat it as leaked: removing the file is not enough.

## Report

State the application ID, version code and name, target API, certificate SHA-256 and which key it
is, check output, and the exact step waiting for approval.
