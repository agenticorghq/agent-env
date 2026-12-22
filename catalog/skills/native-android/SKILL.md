---
name: native-android
description: "Use when writing or debugging Android native code for React Native or Expo: Expo Modules, Turbo Modules, Kotlin or Java bridges, Gradle, AndroidManifest, R8 or ProGuard crashes, 16 KB page size or build failures."
---

# Native Android modules

## Read first

React Native and Expo versions, `android/build.gradle*`, `gradle.properties`, the Gradle wrapper,
AGP, Kotlin, `minSdk`, `compileSdk` and `targetSdk`, and whether `android/` is committed or
generated. If it is generated (`npx expo prebuild`), manual edits are lost: use a config plugin.

## Choose the approach

1. An existing maintained library that supports the New Architecture.
2. In an Expo project, a local Expo Module (`npx create-expo-module@latest --local`) in Kotlin.
3. Otherwise a Turbo Module or Fabric component with a typed Codegen spec.

Do not start new work on the legacy bridge. Current React Native runs only the New Architecture.

## Contract

- Write the TypeScript spec first, shared with iOS. Same names, units, error codes and null behavior
  on both.
- Settle every promise exactly once, on every path: permission denied, no activity, user cancelled,
  activity destroyed.
- Kotlin `Int` is 32-bit and JavaScript numbers are doubles. Pass IDs above 2^53 as strings.

## Lifecycle and threads

- The current activity can be null or change on rotation. Get it when needed; never store it. Use
  the application context for long-lived work.
- Module functions run off the main thread. Switch to `Dispatchers.Main` for views and dialogs.
- Tie coroutines to a scope cancelled when the module is destroyed. Unregister receivers, listeners
  and callbacks.
- Use the Activity Result API. If the process dies while another activity is open, the result
  arrives in a new process.
- Background work belongs in WorkManager. A foreground service needs a declared type, the matching
  permission and a visible reason.

## Platform rules

- Request runtime permissions at use, and handle permanent denial. Include `POST_NOTIFICATIONS` from
  API 33.
- Declare `android:exported` on each component with an intent filter. Treat incoming intents as
  untrusted. `PendingIntent` needs a mutability flag; prefer immutable.
- Apps targeting API 36 draw edge to edge with no opt-out. Handle insets and predictive back.
- 64-bit native libraries must support 16 KB pages: AGP 8.5.1 or later and NDK r28 or later do this
  for code you build. Check prebuilt ones from dependencies:

```sh
$ANDROID_HOME/build-tools/<version>/zipalign -v -c -P 16 4 app-release.apk
llvm-objdump -p libfoo.so | grep LOAD    # every line: align 2**14 or higher
```

- Package visibility: declare apps and intents you query in `<queries>`.

## R8

Release builds rename and remove code. Anything reached by reflection, JNI or serialization needs a
keep rule, shipped in the library's `consumer-rules.pro`. "Works in debug, crashes in release" is
usually this: deobfuscate with the build's `mapping.txt`. From AGP 9, `-keep class A` no longer
keeps the default constructor: add `{ <init>(); }` if it is created by reflection. Do not turn
minification off as the fix.

## Build failures

Read the first `What went wrong`. Then check the version matrix (AGP, Gradle, Kotlin, JDK) against
the React Native version, `./gradlew :app:dependencies` for conflicts, and only then clean. Do not
raise versions at random.

## Verify

```sh
cd android && ./gradlew :app:lintRelease :app:testDebugUnitTest :app:assembleRelease
```

AGP 9 creates unit-test tasks only for the tested build type, debug by default. Install the release
build. Test on the oldest supported API and the newest, with rotation, permission denied, and "Don't
keep activities" on. Signing goes to `android-signing`; keep keystores out of the repository.
Without the Android SDK, say the code was not compiled.
