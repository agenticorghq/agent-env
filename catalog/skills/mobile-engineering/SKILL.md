---
name: mobile-engineering
description: "Use when building mobile features in React Native, Expo or native code: screens and navigation, offline data, push notifications, deep links, permissions, background work, app lifecycle or keyboard and safe-area layout."
---

# Mobile engineering

## Read first

Framework and version, managed or bare workflow, navigation, storage, minimum OS versions, and how
releases go out (store build or over-the-air). For Expo add packages with `npx expo install`, which
picks the version that matches the SDK. If a change needs native code, it needs a new binary: say so
early.

## Lifecycle

- The OS can kill the app at any time in the background. Save drafts and navigation state as they
  change, not on exit.
- On return to the foreground: refresh stale data, check the session, and reconnect sockets. Do not
  refetch everything.
- Background time is short and not guaranteed. Use the platform schedulers, and make each job safe
  to repeat or drop.
- Cancel work when a screen goes away.

## Network and offline

- Decide per feature: online only, cached reads, or queued writes. Say which in the UI.
- Queued writes need a client-generated ID, an order, a retry limit and a visible failure. The
  server deduplicates by that ID.
- Being connected does not mean the API is reachable. React to request results, not only to the
  network status.
- Users run old versions for months. New server responses must not break them; plan a minimum
  supported version.

## Permissions and entry points

- Ask at the moment of use, after explaining why. Handle denied, limited, and denied permanently
  (link to Settings).
- Deep links and notification taps arrive when the app is closed, in the background, or signed out.
  Handle all three, treat parameters as untrusted, and resume the link after sign-in.
- Push tokens change. Send the current one on each launch and remove it on sign-out.

## Interface

- Respect safe areas, the keyboard, rotation, large text and right-to-left layout. Android draws
  edge to edge and has a system back gesture.
- Touch targets are at least 44 pt on iOS and 48 dp on Android.
- Use virtualized lists with stable keys for anything unbounded.
- Follow each platform's convention for back, sheets, pickers and sharing.

## Data

Tokens go in Keychain or Keystore-backed storage, never in plain preferences or AsyncStorage.
Anything shipped in the app, including keys in JavaScript, is public. Clear user data on sign-out.
If queued writes are unsent, send them first or warn the user.

## Hand over

Use `native-ios` or `native-android` for modules and bridges, `ios-signing` or `android-signing` for
release identity, `mobile-performance` for measured slowness, and `mobile-qa` for the device pass.

## Verify

Run type check, lint and tests, then the app on both platforms. Try airplane mode in the middle of a
request, background and return, kill and relaunch, permission denied, and the largest text size. A
simulator does not prove push, camera, performance or release-build behavior. Report the devices and
OS versions used.
