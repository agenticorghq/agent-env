---
name: desktop-release
description: "Use when packaging, signing, notarizing or distributing a desktop app: Developer ID, hardened runtime, DMG or PKG, Windows code signing, MSI or MSIX, Linux packages, auto-update, Gatekeeper or SmartScreen errors."
---

# Desktop release

Uploading, publishing, creating or revoking certificates, and changing an update feed need explicit
approval for that exact action. Preparing and verifying local builds do not.

## Read first

The release workflow, bundler config, entitlements files, version sources and the last release's
artifacts. Keep the application identifier: changing it loses user data, permissions and updates.

## macOS outside the App Store

1. Sign nested code first, from the inside out: helpers, frameworks, then the app. Do not sign with
   `--deep`.
2. Use a Developer ID Application certificate, a secure timestamp and the hardened runtime. A PKG
   also needs a Developer ID Installer certificate.
3. Add only the entitlements the app needs. `disable-library-validation` and
   `allow-unsigned-executable-memory` need a written reason.
4. Notarize and staple:

```sh
codesign --force --timestamp --options runtime --entitlements app.entitlements --sign "$IDENTITY" MyApp.app
ditto -c -k --keepParent MyApp.app MyApp.zip
xcrun notarytool submit MyApp.zip --keychain-profile "$PROFILE" --wait
xcrun stapler staple MyApp.app
```

5. On `Invalid`, read `xcrun notarytool log <id>`. The usual causes are an unsigned nested binary, a
   missing timestamp or a missing runtime flag.
6. If shipping a DMG, sign, notarize and staple the DMG as well.

```sh
codesign --verify --deep --strict --verbose=2 MyApp.app
spctl --assess --type execute --verbose=4 MyApp.app
lipo -archs MyApp.app/Contents/MacOS/MyApp
```

The Mac App Store uses different certificates, requires the sandbox, and does not use notarization.

## Windows

- Sign every EXE, DLL and installer with SHA-256 and an RFC 3161 timestamp, or signatures stop
  validating when the certificate expires.
- New code-signing keys live in hardware or a cloud signing service, so plan CI around that rather
  than a PFX file.
- SmartScreen reputation builds over time. A valid signature does not guarantee no warning on day
  one.
- Check with `signtool verify /pa /v app.exe`. Test install, upgrade in place and uninstall, per
  user and per machine.

## Linux

Build on the oldest distribution supported, because a binary needs at least the glibc version it was
built against. Declare runtime dependencies. Check the desktop entry, icon and MIME types. Publish
checksums and sign the repository or artifacts.

## Updates

- Verify a signature made with a key separate from the download host. Refuse downgrades.
- Test the real path: install the previous public version and update it. Then test an interrupted
  download.
- Roll out in stages. Keep the previous version available, and know how to stop the rollout.

## Release check

Version matches in every file and in the About window; built from a clean tag in CI; symbols
archived; third-party licenses included; the downloaded artifact opened on a clean machine for each
OS and architecture. Keep signing secrets in the CI secret store, out of logs, and unavailable to
pull requests from forks.

Report the artifacts, their hashes, signature and notarization output, and which platforms were not
opened.
