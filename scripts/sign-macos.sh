#!/usr/bin/env bash
# Sign and optionally notarize a standalone macOS AgentEnv binary.
# Works both in GitHub Actions (ephemeral keychain from BUILD_CERTIFICATE_BASE64)
# and locally (using an existing Developer ID Application identity in your keychain).
set -euo pipefail
umask 077

if [ "$#" -lt 1 ]; then
  echo "Usage: $0 <path-to-macos-binary> [path-to-entitlements]" >&2
  exit 2
fi

BINARY_PATH="$1"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ENTITLEMENTS_PATH="${2:-$SCRIPT_DIR/../packaging/macos/agent-env.entitlements}"
SIGNING_IDENTIFIER="${APPLE_SIGNING_IDENTIFIER:-com.agenticorghq.agent-env}"

if [ "$(uname -s)" != "Darwin" ]; then
  echo "macOS signing requires Darwin (macOS); skipping on $(uname -s)." >&2
  exit 2
fi

if [ ! -f "$BINARY_PATH" ]; then
  echo "Binary not found: $BINARY_PATH" >&2
  exit 2
fi

if [ ! -f "$ENTITLEMENTS_PATH" ]; then
  echo "Entitlements file not found: $ENTITLEMENTS_PATH" >&2
  exit 2
fi

TMP_DIR="$(mktemp -d "${RUNNER_TEMP:-/tmp}/agent-env-sign.XXXXXX")"
KEYCHAIN_PATH=""
PREV_KEYCHAINS=()

cleanup() {
  if [ -n "$KEYCHAIN_PATH" ]; then
    if [ "${#PREV_KEYCHAINS[@]}" -gt 0 ]; then
      security list-keychains -d user -s "${PREV_KEYCHAINS[@]}" >/dev/null 2>&1 || true
    fi
    security delete-keychain "$KEYCHAIN_PATH" >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:-}"

if [ -n "${BUILD_CERTIFICATE_BASE64:-}" ]; then
  if [ -z "${P12_PASSWORD:-}" ]; then
    echo "P12_PASSWORD is required when BUILD_CERTIFICATE_BASE64 is set." >&2
    exit 2
  fi
  CERT_PATH="$TMP_DIR/certificate.p12"
  KEYCHAIN_PATH="$TMP_DIR/app-signing.keychain-db"
  KEYCHAIN_PW="${KEYCHAIN_PASSWORD:-$(openssl rand -hex 24)}"

  # Save existing user keychains so cleanup restores them cleanly.
  while IFS= read -r line; do
    kc="$(echo "$line" | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')"
    [ -n "$kc" ] && PREV_KEYCHAINS+=("$kc")
  done < <(security list-keychains -d user)

  printf '%s' "$BUILD_CERTIFICATE_BASE64" | base64 --decode > "$CERT_PATH"
  chmod 600 "$CERT_PATH"

  security create-keychain -p "$KEYCHAIN_PW" "$KEYCHAIN_PATH"
  security set-keychain-settings -lut 21600 "$KEYCHAIN_PATH"
  security unlock-keychain -p "$KEYCHAIN_PW" "$KEYCHAIN_PATH"
  security import "$CERT_PATH" -P "$P12_PASSWORD" -A -t cert -f pkcs12 -k "$KEYCHAIN_PATH"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KEYCHAIN_PW" "$KEYCHAIN_PATH" >/dev/null
  security list-keychains -d user -s "$KEYCHAIN_PATH" "${PREV_KEYCHAINS[@]}"

  if [ -z "$SIGNING_IDENTITY" ]; then
    if [ -n "${APPLE_TEAM_ID:-}" ]; then
      SIGNING_IDENTITY="$(security find-identity -v -p codesigning "$KEYCHAIN_PATH" \
        | sed -n 's/.*"\(Developer ID Application:.*('"$APPLE_TEAM_ID"')\)"/\1/p' | head -n 1)"
    fi
    if [ -z "$SIGNING_IDENTITY" ]; then
      SIGNING_IDENTITY="$(security find-identity -v -p codesigning "$KEYCHAIN_PATH" \
        | sed -n 's/.*"\(Developer ID Application:[^"]*\)"/\1/p' | head -n 1)"
    fi
  fi
else
  if [ -z "$SIGNING_IDENTITY" ]; then
    if [ -n "${APPLE_TEAM_ID:-}" ]; then
      SIGNING_IDENTITY="$(security find-identity -v -p codesigning \
        | sed -n 's/.*"\(Developer ID Application:.*('"$APPLE_TEAM_ID"')\)"/\1/p' | head -n 1)"
    else
      SIGNING_IDENTITY="$(security find-identity -v -p codesigning \
        | sed -n 's/.*"\(Developer ID Application:[^"]*\)"/\1/p' | head -n 1)"
    fi
  fi
fi

if [ -z "$SIGNING_IDENTITY" ]; then
  echo "Could not find a 'Developer ID Application' signing identity. Set APPLE_SIGNING_IDENTITY or BUILD_CERTIFICATE_BASE64." >&2
  exit 2
fi

echo "Signing $(basename "$BINARY_PATH") with Hardened Runtime ($SIGNING_IDENTIFIER)..."
CODESIGN_ARGS=(
  --force
  --verbose=2
  --timestamp
  --options runtime
  --identifier "$SIGNING_IDENTIFIER"
  --entitlements "$ENTITLEMENTS_PATH"
  --sign "$SIGNING_IDENTITY"
)
if [ -n "$KEYCHAIN_PATH" ]; then
  CODESIGN_ARGS+=(--keychain "$KEYCHAIN_PATH")
fi

codesign "${CODESIGN_ARGS[@]}" "$BINARY_PATH"
codesign --verify --deep --strict --verbose=2 "$BINARY_PATH"

if [ "${SKIP_NOTARIZATION:-0}" = "1" ]; then
  echo "Skipping notarization (SKIP_NOTARIZATION=1)."
  exit 0
fi

NOTARY_AUTH_ARGS=()
if [ -n "${APPLE_API_KEY_BASE64:-}" ] && [ -n "${APPLE_API_KEY_ID:-}" ] && [ -n "${APPLE_API_ISSUER_ID:-}" ]; then
  API_KEY_PATH="$TMP_DIR/AuthKey.p8"
  printf '%s' "$APPLE_API_KEY_BASE64" | base64 --decode > "$API_KEY_PATH"
  chmod 600 "$API_KEY_PATH"
  NOTARY_AUTH_ARGS=(
    --key "$API_KEY_PATH"
    --key-id "$APPLE_API_KEY_ID"
    --issuer "$APPLE_API_ISSUER_ID"
  )
  echo "Using App Store Connect API Key ($APPLE_API_KEY_ID) for notarization."
elif [ -n "${APPLE_DEV_ID:-}" ] && [ -n "${APPLE_DEV_PASSWORD:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ]; then
  NOTARY_AUTH_ARGS=(
    --apple-id "$APPLE_DEV_ID"
    --password "$APPLE_DEV_PASSWORD"
    --team-id "$APPLE_TEAM_ID"
  )
  echo "Using Apple ID + App-Specific Password for notarization."
fi

if [ "${#NOTARY_AUTH_ARGS[@]}" -gt 0 ]; then
  ZIP_PATH="$TMP_DIR/$(basename "$BINARY_PATH").zip"
  NOTARY_OUT="$TMP_DIR/notary.json"
  echo "Submitting $(basename "$BINARY_PATH") to Apple notarization service..."
  ditto -c -k --keepParent "$BINARY_PATH" "$ZIP_PATH"
  set +e
  xcrun notarytool submit "$ZIP_PATH" \
    "${NOTARY_AUTH_ARGS[@]}" \
    --wait \
    --output-format json > "$NOTARY_OUT"
  NOTARY_RC=$?
  set -e
  cat "$NOTARY_OUT"
  if [ "$NOTARY_RC" -ne 0 ] || ! grep -q '"status"[[:space:]]*:[[:space:]]*"Accepted"' "$NOTARY_OUT"; then
    SUBMISSION_ID="$(sed -n 's/.*"id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$NOTARY_OUT" | head -n 1)"
    if [ -n "$SUBMISSION_ID" ]; then
      echo "Fetching notarization log for submission $SUBMISSION_ID..." >&2
      xcrun notarytool log "$SUBMISSION_ID" \
        "${NOTARY_AUTH_ARGS[@]}" >&2 || true
    fi
    echo "Apple notarization failed for $(basename "$BINARY_PATH")." >&2
    exit 1
  fi
  echo "Notarization accepted for $(basename "$BINARY_PATH")."
else
  echo "Notarization credentials (APPLE_API_KEY_* or APPLE_DEV_*) not set; signed without notarization."
fi
