---
name: desktop-engineering
description: "Use when building desktop application behavior: windows, menus, shortcuts, tray, file handling, background work, offline state, deep links, single instance, or OS integration on macOS, Windows or Linux."
---

# Desktop engineering

Use the stack skill (`tauri-engineering`, `swiftui-engineering`) for framework detail and
`desktop-release` for shipping.

## What desktop users expect

| Area | Behavior |
|---|---|
| Windows | Reopen where they were, but on a visible screen if a monitor is gone. Closing the last window quits on Windows and Linux, and usually not on macOS |
| Menus | Standard items in standard places. Every command is in a menu or palette, not only behind a shortcut |
| Shortcuts | Cmd on macOS, Ctrl elsewhere. Do not take over system shortcuts or text-editing keys |
| Quit | Offer to save unsaved work, and let the user cancel. Survive a forced quit without losing data |
| Second launch | Focus the running instance and hand over the file or link |
| Sleep and wake | Timers, sockets and tokens are stale after wake. Reconnect |
| Display | Mixed scale factors, dark mode, high contrast, and changes while running |

## Data and files

- Use the OS locations for config, data, cache and logs. Never write next to the executable.
- Write to a temporary file in the same directory, sync it to disk (`fsync` or the platform's
  equivalent), then rename.
- Version the on-disk format. Migrate forward with a backup. An older app opening newer data must
  refuse rather than overwrite.
- Files change underneath the app. Detect external edits before saving, and watch with a debounce.
- Assume no network, slow network drives, paths with spaces and non-ASCII names, case-insensitive
  filesystems, and files locked by another process (Windows).
- Store secrets in Keychain, Credential Manager or Secret Service.

## Structure

- The UI thread only draws and dispatches. Disk, network and CPU work runs elsewhere, reports
  progress and can be cancelled.
- Put OS services (files, notifications, keychain, clock) behind small interfaces owned by the
  feature. Keep `if macOS` branches out of business code.
- Request a permission when the feature is used, explain why, and keep working when it is refused.
- Deep links and opened files are untrusted input. A link never triggers a destructive action
  without confirmation.

## Verify

Run the packaged build: sandboxing, entitlements, paths and permissions differ from development.
Check first launch on a clean profile, upgrade over the previous version, launch offline, launch
with corrupt settings, and keyboard-only use. Report the OS versions and architectures actually run,
and list the rest as untested.
