---
name: mobile-qa
description: "Use when testing a mobile feature or release candidate, reproducing a device-specific bug, choosing a device matrix, or writing Maestro, Detox, XCUITest or Espresso tests."
---

# Mobile QA

## Plan

Read the change first and list what it can break. Test that, plus the main journey. Choose devices
by risk:

- the oldest supported OS and the newest, on each platform
- one small screen, one large or foldable, and one low-end Android phone
- a non-Google Android skin, such as Samsung, for notifications, background work and permissions

Use real devices for camera, push, biometrics, Bluetooth, performance and background behavior.

## Scenarios

| Area | Try |
|---|---|
| Install | Clean install, and upgrade from the public version with real data |
| Lifecycle | Background for a minute, kill, relaunch. On Android also "Don't keep activities" |
| Interruptions | Call, notification, lock, split screen, rotation in the middle of a task |
| Network | Offline at start, lost during a request, slow, back online. Tap submit twice |
| Permissions | Denied, limited, revoked in Settings while the app is in the background |
| Entry | Deep link and push with the app closed, in the background, and signed out |
| Display | Largest text, dark mode, right-to-left, long translations, keyboard over inputs |
| Accessibility | The main journey with VoiceOver and TalkBack |
| Device state | Low storage, low power mode, wrong clock, another time zone |

## Reproduce a bug

1. Get the app version and build, device, OS, account state and exact steps.
2. Reproduce on the same build. Then vary one thing at a time: OS, device, account, network.
3. Collect evidence: `adb logcat --pid=$(adb shell pidof -s <package>)` or `xcrun simctl spawn
   booted log stream`, a screen recording, and the symbolicated crash.
4. State how often it happens, such as 4 of 10. If it does not reproduce, say what was tried.

## Automate

- Automate the few journeys that must never break. Keep the rest at unit or component level.
- Select by accessibility ID or visible text. Wait for a condition, never for a fixed time.
- Each test creates its own data and starts from a known state.
- Quarantine is not a fix for a flaky test: find the race.

## Boundaries

Use test accounts and sandbox payments. Do not wipe a device, change someone's personal device
settings, or upload builds without approval. Remove personal data from logs and recordings.

## Report

A table of scenario, device, OS, build and result. For each defect: steps, expected, actual,
frequency, evidence and severity. List what was not tested, and say clearly whether the build is
good to ship and why.
