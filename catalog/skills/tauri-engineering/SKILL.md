---
name: tauri-engineering
description: "Use when building or reviewing a Tauri 2 desktop or mobile app: commands and IPC, capabilities and permissions, plugins, filesystem or shell access, windows, tray, sidecars, updater or bundling."
---

# Tauri 2

## Read first

- `src-tauri/tauri.conf.json`, `src-tauri/capabilities/`, `build.rs`, `Cargo.toml` and the frontend
  `package.json`.
- Keep `tauri` and `@tauri-apps/api` on the same minor version, and each plugin's crate and npm
  package too. `npm run tauri info` lists them. Add plugins with `npm run tauri add <name>`, which
  updates both sides and the capability.
- Tauri 1 code (`allowlist`, `@tauri-apps/api/tauri`, `tauri::api`) does not work in 2.

## Trust boundary

Treat the webview as untrusted: one injected script can call every command the window may call.

- **App commands are open to every window by default.** Capabilities restrict them only after they
  are declared in `build.rs`:

```rust
fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&["scan_folder", "save_file"]),
    ))
    .expect("tauri build script failed");
}
```

  Then grant `allow-scan-folder` and so on in the capability of the window that needs it.
- Give each window its own capability with the narrowest permissions. Avoid `"windows": ["*"]`,
  `fs:default` with a broad scope, and `shell:allow-execute` without a fixed command and argument
  validators.
- Set a `csp`; `null` turns it off. Load no remote scripts. Do not grant IPC to remote URLs unless
  the app needs it.
- Validate in Rust, not in TypeScript. For paths: `canonicalize`, then check `starts_with(base)`.
  Keep the base folder in Rust state, set from the native dialog, not from an argument.
- Prefer a narrow command (`save_note(id, text)`) to a general one (`write_file(path, bytes)`).
- Secrets go in the OS keychain, not in the frontend or the store plugin.

## Commands

- A command without `async` runs on the main thread and freezes the UI. Make anything that does I/O
  `async`, and move blocking or CPU work to `tauri::async_runtime::spawn_blocking`.
- An async command that borrows (`&str`, `State<'_, T>`) must return a `Result`.
- Return `Result<T, E>` with a serializable error enum, so the frontend can branch on a code rather
  than parse text.
- Rust `snake_case` arguments are `camelCase` in `invoke`. Put all `invoke` calls behind one typed
  module.
- For progress or large output use `tauri::ipc::Channel<T>`, throttled. Events are broadcast and
  suit small notifications.
- Long work needs cancellation, and must stop when the window closes.
- `manage` a type once. Asking for a `State` type that was never managed panics at runtime. Do not
  hold a `std::sync::Mutex` guard across `.await`.
- Remove listeners on unmount: `listen` returns a promise of the unlisten function.

## Files

Save by writing a temporary file in the same directory and renaming it. Detect that the file changed
on disk since it was read. Do not follow symlinks out of the chosen folder.

## Platforms

- The webview is WebView2 on Windows, WKWebView on macOS and WebKitGTK on Linux. Check each for the
  CSS and JavaScript used; Chrome alone proves little.
- Use the path API, never hardcoded separators or home directories.
- Updater signatures use Tauri's own key, separate from OS code signing. Losing that private key
  means installed apps can no longer update.
- Use `desktop-release` for signing, notarization and publishing.

## Verify

```sh
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
npm run build
npm run tauri build -- --debug
```

- Put logic in plain functions that take paths and callbacks, and unit test them with a temporary
  directory. Commands stay thin.
- Run the built app, not only `tauri dev`: CSP, asset paths and permissions differ. WebdriverIO with
  `@wdio/tauri-service` tests all three systems. Its default provider needs
  `tauri-plugin-wdio-webdriver`, registered in debug builds only, so check the release build
  separately. Plain `tauri-driver` covers only Windows and Linux.
- Confirm that a command a window should not have is refused.

Report which operating systems were built and run, and which were not.
