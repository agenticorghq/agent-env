---
name: native-ios
description: "Use when writing or debugging iOS native code for React Native or Expo: Expo Modules, Turbo Modules, Fabric views, Swift or Objective-C bridges, Podfile, Info.plist, entitlements, config plugins or Xcode build failures."
---

# Native iOS modules

## Read first

React Native and Expo versions, whether dependencies come from CocoaPods (`Podfile`) or Swift
Package Manager, deployment target, Swift version, and whether `ios/` is committed or generated. If
it is generated (`npx expo prebuild`), manual edits are lost: use a config plugin.

## Choose the approach

1. An existing maintained library that supports the New Architecture.
2. In an Expo project, a local Expo Module (`npx create-expo-module@latest --local`): Swift, typed,
   little boilerplate.
3. Otherwise a Turbo Module or Fabric component with a typed Codegen spec.

Do not start new work on the legacy `RCT_EXPORT_MODULE` bridge. Current React Native runs only the
New Architecture.

## Contract

- Write the TypeScript spec first. Keep it small, and pass plain values, not JSON strings.
- Reject with a stable `code` and a useful message. Cover: permission denied, unavailable on this
  device, cancelled by the user, and timeout.
- Settle every promise exactly once, on every path, including when the user dismisses system UI.
- Events need start and stop. Do not observe when nobody listens. Remove observers when the module
  is destroyed.
- State what happens on Android and web.

## Threads and memory

- Module methods do not run on the main thread by default. UIKit calls must: use `@MainActor` or the
  framework's main-queue option.
- Never block the JavaScript or main thread with synchronous work.
- Capture `self` weakly in stored closures. Delegates are weak, so keep a strong reference to the
  delegate object until it finishes.
- Present from the top view controller of the active scene, and handle there being none.

## Project settings

- Every protected API needs its usage string in `Info.plist`, or the app crashes on first use. Write
  the real reason; review reads it.
- Required-reason APIs and collected data belong in `PrivacyInfo.xcprivacy`, including those of
  bundled SDKs.
- Entitlements must match the provisioning profile. Changing them, the bundle ID or signing goes to
  `ios-signing`. Never change signing to make a build pass.
- App extensions are separate processes with small memory limits. Share data through an app group.

## Build failures

Read the first error, not the last. Then, in order: `pod install` (CocoaPods projects only), clean
DerivedData for this project, check the Xcode version against the React Native version, check
`use_frameworks!` compatibility, and check the architecture. Change one thing at a time and keep the
`Podfile.lock` diff small.

## Verify

```sh
cd ios && pod install && cd ..    # skip in a Swift Package Manager project
xcodebuild -workspace ios/App.xcworkspace -scheme App -configuration Release -sdk iphonesimulator build CODE_SIGNING_ALLOWED=NO
```

Run a Release build: dead-code stripping and optimization expose problems Debug hides. Test on a
device for hardware features, on the oldest supported iOS, with the permission denied, and after a
JavaScript reload. This needs macOS and Xcode; without them, say the native code was not compiled.
