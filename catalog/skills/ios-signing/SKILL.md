---
name: ios-signing
description: "Use when preparing or fixing Apple code signing, provisioning profiles, entitlements, TestFlight or App Store uploads, EAS or fastlane credentials, or errors such as 'no matching provisioning profile'."
---

# iOS signing and distribution

These need explicit approval for the exact action: revoking or creating certificates, registering or
changing identifiers or capabilities, uploading a build, submitting for review, releasing. Reading
and local validation do not.

## Identify the setup

Find who manages signing before touching anything: Xcode automatic, fastlane match, EAS
(`eas.json`), or CI secrets. Mixing them creates duplicate certificates. Record the team ID, bundle
ID of each target including extensions, the entitlements, and the certificate and profile types.

| Build | Certificate | Profile |
|---|---|---|
| Device development | Apple Development | Development, with device list |
| Ad hoc | Apple Distribution | Ad Hoc, with device list |
| TestFlight and App Store | Apple Distribution | App Store |
| Simulator | none | none |

TestFlight uses the App Store profile. A device missing from the list affects only development and
ad hoc builds.

## Diagnose

Compare three things: what the app asks for, what the profile allows, and what identity is
available.

```sh
security find-identity -v -p codesigning
security cms -D -i profile.mobileprovision        # team, app ID, entitlements, expiry, certificates
codesign -d --entitlements - --xml App.app | plutil -p -
```

| Error | Usual cause |
|---|---|
| Profile doesn't include the entitlement | Capability not enabled on the identifier, or the profile predates it. Regenerate the profile |
| No signing certificate found | The private key is missing from this machine, not only the certificate |
| Profile doesn't include signing certificate | Profile made for another certificate |
| Works locally, fails in CI | Keychain locked, not in the search list, or no partition list set for `codesign` |
| Extension fails, app is fine | Each extension needs its own bundle ID and profile |

Do not revoke a certificate to clear an error: it breaks every teammate and pipeline that uses it.
Apps already on the App Store keep working.

## Before an upload

- Requirements change yearly: check developer.apple.com/news/upcoming-requirements and
  developer.apple.com/app-store/submissions. In December 2026, uploads need the iOS 26 SDK (Xcode
  26) or later and a minimum target of iOS 13 or later. From April 2027, uploads need the iOS 27 SDK
  and a minimum target of iOS 15 or later.
- The build number is higher than the last upload for this version.
- Privacy manifest, required-reason APIs, usage strings and export compliance
  (`ITSAppUsesNonExemptEncryption`) are correct.
- Push uses the production environment in TestFlight and App Store builds.
- Archive in Release, export, and validate the archive. Keep the dSYMs.

## Secrets

Prefer an App Store Connect API key with the smallest role to a personal Apple ID. Keep `.p8`,
`.p12` and profiles in the secret store. Never print or commit them. Use a temporary keychain in CI
and delete it afterwards. If a key leaked, revoke it, after approval.

## Report

State the bundle IDs, profile and certificate names with expiry dates, version and build number,
validation output, and the exact step waiting for approval.
