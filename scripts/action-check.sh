#!/usr/bin/env bash
# Entry point of the AgentEnv check action (action.yml): download a release binary, verify its
# checksum, and run `agent-env apply --check`. Installs nothing outside RUNNER_TEMP.
set -euo pipefail

fail() {
  echo "::error title=AgentEnv::$1"
  exit 2
}

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=darwin ;;
  *) fail "The AgentEnv check runs on Linux and macOS runners only." ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) fail "Unsupported runner architecture: $(uname -m)" ;;
esac

tag_re='^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$'
version="${INPUT_VERSION:-}"
if [ -z "$version" ] && [[ "${ACTION_REF:-}" =~ $tag_re ]]; then
  version="$ACTION_REF"
fi
if [ -z "$version" ]; then
  release=latest/download
elif [[ "$version" =~ $tag_re ]]; then
  release="download/$version"
else
  fail "Invalid version input; expected a release tag such as v0.2.0."
fi

tmp="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/agent-env-check.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
name="agent-env-$os-$arch"
url="https://github.com/agenticorghq/agent-env/releases/$release/$name"
for suffix in .sha256 ''; do
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$tmp/$name$suffix" "$url$suffix" ||
    fail "Could not download $url$suffix"
done
expected="$(awk '{print $1; exit}' "$tmp/$name.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$name" | awk '{print $1}')"
else
  actual="$(shasum -a 256 "$tmp/$name" | awk '{print $1}')"
fi
[ "${#expected}" -eq 64 ] && [ "$actual" = "$expected" ] || fail "Release checksum mismatch."
chmod 755 "$tmp/$name"
"$tmp/$name" version

code=0
"$tmp/$name" apply --check >"$tmp/result" || code=$?
cat "$tmp/result"
# Native plugins are verified against receipts that stay on each person's machine, so a fresh
# checkout always reports them as pending. Only file drift is meaningful here.
if [ "$code" -eq 1 ] && awk '
  index($0, "[native receipt/config pending] ") == 1 { plugins++; next }
  /^\[/ { files++ }
  END { exit !(plugins && !files) }' "$tmp/result"; then
  echo "::notice title=AgentEnv::Agent files match. Native plugins cannot be verified on a CI runner and were skipped."
  code=0
fi
case "$code" in
  0) ;;
  1) echo "::error title=AgentEnv drift::Agent files do not match .agents/env.lock.json. Restore edited files, or run 'agent-env apply' and commit the result. The log lists the files." ;;
  *) echo "::error title=AgentEnv::The check could not run (exit $code); see the log." ;;
esac
exit "$code"
