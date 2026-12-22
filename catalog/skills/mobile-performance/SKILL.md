---
name: mobile-performance
description: "Use when a mobile app starts slowly, drops frames, stutters while scrolling or animating, leaks memory, drains battery, or ships a large binary, in React Native, Expo or native code."
---

# Mobile performance

No change without a measurement before and after, on the same device, with a release build.
Development builds and simulators give misleading numbers.

## Measure

1. Write down the symptom, the device, the OS and the steps.
2. Record at least five runs. Report the median and the worst.
3. Find which thread or phase is responsible before editing.

| Symptom | Tool |
|---|---|
| Startup | Android: `adb shell am start -W`, Macrobenchmark, Perfetto. iOS: App Launch template in Instruments |
| Dropped frames | Android: `adb shell dumpsys gfxinfo <package>`, Perfetto. iOS: Animation Hitches |
| JavaScript work | React Native DevTools profiler and React Profiler |
| Native CPU | Android Studio profiler; Time Profiler |
| Memory | Heap snapshots, Allocations, Leaks, `adb shell dumpsys meminfo <package>` |
| Binary size | Bundle visualizer, `bundletool`, App Thinning report |

A frame has 16.7 ms at 60 Hz and 8.3 ms at 120 Hz. For real users, watch Android vitals and Xcode
Organizer; they outrank a lab result.

## React Native causes, by frequency

- **Renders:** new object or function props, context that changes often, or state kept too high.
  Move state down. If the React Compiler is on, look for components it skipped before adding `memo`.
- **Lists:** no virtualization, unstable keys, heavy rows, full-size images. Use the project's list
  library, a cheap row, and thumbnails sized for the cell.
- **Animations on the JavaScript thread:** move them to Reanimated worklets or the native driver. Do
  not call `setState` per frame.
- **Startup:** heavy imports, work before the first screen, waiting for the network. Defer it, and
  show cached content first.
- **Memory:** listeners and timers without cleanup, images kept at full resolution, unbounded
  caches.
- **Logging and polyfills:** remove `console.*` in release builds. Confirm Hermes is on.

Libraries that do not support the New Architecture are a frequent cause of odd frame drops. Check
their status before rewriting the app's own code.

## Native causes

Main-thread I/O or decoding, layout nested too deeply, overdraw, synchronous SDK setup in
`Application.onCreate` or `didFinishLaunching`, and missing Baseline Profiles on Android.

## Change and prove

Change one thing, measure again, and revert it if the gain is within noise. Test the slowest
supported device, not the newest. Add a budget or a benchmark to CI for anything fixed twice.

Report the table of before and after, the device and build type, the change responsible, and what is
still slow. If no device was available, give the hypothesis and the measurement plan, and do not
claim a speedup.
