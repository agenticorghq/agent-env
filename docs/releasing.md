# Releasing & Apple Code Signing

AgentEnv publishes multi-platform standalone binaries (**macOS ARM64**, **macOS x64**, **Linux x64**, **Linux ARM64**, **Windows x64**) with SHA-256 checksums, GitHub Build Provenance Attestations, and optional Apple Developer ID code signing + notarization.

---

## 1. Versioning & Publishing a Release

Merges to `main` run CI only (never auto-releasing). Releases use SemVer tags (`vX.Y.Z` for stable, `vX.Y.Z-rc.N` for prereleases).

### Recommended: 1-Click GitHub Action (**Cut Release**)

Open **GitHub → Actions → Cut Release → Run workflow** (or via CLI `gh workflow run cut-release.yml`):

| Input | Default | Behavior |
| --- | --- | --- |
| `bump` | `auto` | `auto` inspects commits since the last tag (`feat:` → minor, `fix:`/`chore:` → patch, `BREAKING CHANGE`/`!:` → minor on `0.x` or major on `>=1.0`); or pick explicit `patch`, `minor`, `major`, `rc`. |
| `prerelease` | `false` | Publishes as `-rc.N` (e.g. `v0.2.0-rc.1` → `v0.2.0-rc.2`). Run again with `bump: auto` and `prerelease: false` to promote `v0.2.0-rc.2` → stable `v0.2.0`. |
| `custom_version` | *(empty)* | Explicit SemVer override (e.g. `1.0.0` or `2.0.0-rc.1` on a `v2` staging branch). |
| `dry_run` | `false` | Prints the computed version and included commits to the workflow summary without committing, tagging, or publishing. |

Example CLI invocations:

```sh
# Preview the next release without publishing:
gh workflow run cut-release.yml --repo agenticorghq/agent-env -f bump=auto -f dry_run=true

# Cut the next stable release automatically from commits since the last tag:
gh workflow run cut-release.yml --repo agenticorghq/agent-env -f bump=auto

# Cut a release candidate (e.g. v0.2.0-rc.1, then v0.2.0-rc.2):
gh workflow run cut-release.yml --repo agenticorghq/agent-env -f bump=rc
```

### Alternative: Manual Local Bump & Tag

```sh
# Bump Cargo.toml, Cargo.lock, and catalog/agent-env.yml together:
node --experimental-strip-types scripts/bump-version.ts patch  # 0.1.0 -> 0.1.1 (or: minor, major, 0.2.0-rc.1)

# Commit, tag, and push to trigger CI, signing, notarization, attestations, and GitHub Release:
git commit -am "chore(release): v0.1.1"
git tag -a v0.1.1 -m "Release v0.1.1"
git push origin main v0.1.1
```

What CI (`.github/workflows/agent-env.yml`, called directly on `v*` tag pushes or via `Cut Release`) does:

1. **Test (`ubuntu-latest`):** verifies single-implementation guard, `Cargo.toml` / `Cargo.lock` / `catalog/agent-env.yml` / tag version parity, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, and `cargo test --locked --test source_smoke -- --ignored`.
2. **Build (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`):** compiles each stripped standalone Rust binary with the embedded SemVer version (`agent-env 0.1.1 (<tag-or-sha>)`), signs & notarizes macOS binaries with strict zero-JIT Hardened Runtime when Apple secrets are configured, runs the full smoke suite against the signed binary, and writes `.sha256` checksums. A separate job builds `windows-x64` (unsigned) and runs `scripts/windows-smoke.sh` and `install.ps1`.
3. **Release:** verifies all 10 artifacts + SHA-256 checksums, publishes GitHub Artifact Build Provenance Attestations (`actions/attest-build-provenance`), and creates the GitHub Release atomically (stable for `vX.Y.Z`, prerelease for `vX.Y.Z-*`) with categorized auto-generated release notes (`.github/release.yml`).
4. **Homebrew:** after a stable release, regenerates `Formula/agent-env.rb` from the published checksums with `scripts/update-homebrew.ts` and commits it to the default branch. This repository is its own tap. If that job fails, the release is still published; re-run the job.

---

## 2. Setting Up Apple Code Signing & Notarization

To remove macOS Gatekeeper warnings ("cannot be verified" / `SIGKILL`), you need an active **Apple Developer Program** membership ($99/year) and a **Developer ID Application** certificate.

### Step A — Create & export a `Developer ID Application` certificate (`.p12`)

1. Open **Keychain Access** on macOS → **Certificate Assistant** → **Request a Certificate From a Certificate Authority...**
   - Enter your email, choose **Saved to disk**, and save `CertificateSigningRequest.certSigningRequest`.
2. Go to **Apple Developer Portal** → [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list) → click **+**.
   - Select **Developer ID Application** (under *Software*) → **Continue** → upload the `.certSigningRequest` → download `developerID_application.cer`.
3. Double-click `developerID_application.cer` to import it into your **login** keychain in Keychain Access.
4. In Keychain Access → **My Certificates**, expand `Developer ID Application: ...`, select the certificate + private key → right-click → **Export 2 items...**
   - Format: **Personal Information Exchange (`.p12`)**
   - Set a strong export password (this becomes `P12_PASSWORD`).
5. Base64-encode the `.p12` file (without line breaks):
   ```sh
   base64 -i developer-id-application.p12 | tr -d '\n' > cert.b64
   ```

### Step B — Create an App Store Connect API Key for Notarization (Recommended)

Using an **App Store Connect API Key (`.p8`)** avoids putting any Apple ID password or 2FA account into CI:

1. Sign in to [App Store Connect → Users and Access → Integrations → App Store Connect API](https://appstoreconnect.apple.com/access/integrations/api) (Team Keys tab).
2. Click **+** → name it `agent-env-notary` → select the **`Developer`** role (minimum role required for notarization; cannot submit apps for App Store Review, manage team admins, or access financial/tax settings).
3. Click **Generate**, copy the **Issuer ID** (top of page, UUID format → `APPLE_API_ISSUER_ID`) and the **Key ID** (`APPLE_API_KEY_ID`), and download `AuthKey_<KEY_ID>.p8` (one-time download!).
4. Base64-encode the `.p8` key:
   ```sh
   base64 -i AuthKey_<KEY_ID>.p8 | tr -d '\n' > api-key.b64
   ```

*(Fallback: `scripts/sign-macos.sh` also supports `APPLE_DEV_ID` + `APPLE_DEV_PASSWORD` + `APPLE_TEAM_ID` using a dedicated Apple ID with an App-Specific Password from [account.apple.com](https://account.apple.com) if you prefer not to use an API Key.)*

### Step C — Add GitHub Actions Secrets to `agenticorghq/agent-env`

Configure these at the organization level (`agenticorghq` → **Settings → Secrets and variables → Actions**) or repo level (`agenticorghq/agent-env`):

```sh
# Signing certificate (.p12)
gh secret set APPLE_BUILD_CERTIFICATE_BASE64 --repo agenticorghq/agent-env < cert.b64
gh secret set APPLE_P12_PASSWORD             --repo agenticorghq/agent-env

# Notarization via App Store Connect API Key (Recommended)
gh secret set APPLE_API_KEY_BASE64     --repo agenticorghq/agent-env < api-key.b64
gh secret set APPLE_API_KEY_ID         --repo agenticorghq/agent-env
gh secret set APPLE_API_ISSUER_ID      --repo agenticorghq/agent-env
```

Optional overrides:

| Secret / Variable | Purpose |
| --- | --- |
| `APPLE_TEAM_ID` *(secret, optional for API key)* | 10-char Apple Team ID. Used to narrow cert lookup if `.p12` has multiple identities (required only if using fallback `APPLE_DEV_ID` notarization). |
| `APPLE_SIGNING_IDENTITY` *(secret, optional)* | Exact `"Developer ID Application: Org Name (TEAMID)"` string if your `.p12` contains multiple certificates. Auto-detected when omitted. |
| `APPLE_SIGNING_IDENTIFIER` *(env, optional)* | Reverse-DNS signing identifier; defaults to `com.agenticorghq.agent-env`. |
| `KEYCHAIN_PASSWORD` *(secret, optional)* | Ephemeral CI keychain password. Auto-generated with `openssl rand -hex 24` when omitted. |
| `APPLE_DEV_ID` / `APPLE_DEV_PASSWORD` *(secrets, fallback)* | Fallback notarization credentials if not using an App Store Connect API Key. |
| `REQUIRE_APPLE_SIGNING` *(repo variable, optional)* | Set to `true` once secrets are configured so `v*` tag releases fail closed if signing secrets are ever missing. |

Delete temporary key files once stored safely:

```sh
rm -f cert.b64 api-key.b64
```

---

## 3. Verifying a Signed Release

Users can verify macOS signatures and GitHub Build Provenance Attestations locally:

```sh
# Verify macOS Developer ID signature + Hardened Runtime:
codesign --verify --deep --strict --verbose=2 ~/.local/bin/agent-env
codesign -dv --verbose=4 ~/.local/bin/agent-env

# Verify GitHub Build Provenance Attestation:
gh attestation verify ~/.local/bin/agent-env --repo agenticorghq/agent-env
```

## 4. Local Signing (Optional)

If your `Developer ID Application` certificate is in your local login keychain:

```sh
cargo build --release --locked
APPLE_TEAM_ID=YOURTEAMID APPLE_DEV_ID=you@example.com APPLE_DEV_PASSWORD=xxxx-xxxx-xxxx-xxxx \
  ./scripts/sign-macos.sh target/release/agent-env
```
