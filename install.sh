#!/bin/sh
# HTTPS release download via curl; executable activation is shared with the in-process updater.
set -eu
umask 077
repo=agenticorghq/agent-env
command -v curl >/dev/null 2>&1 || { echo "curl is required to install AgentEnv." >&2; exit 2; }
case "$(uname -s)" in Darwin) os=darwin;; Linux) os=linux;; *) echo "Unsupported OS" >&2; exit 2;; esac
case "$(uname -m)" in arm64|aarch64) arch=arm64;; x86_64|amd64) arch=x64;; *) echo "Unsupported architecture" >&2; exit 2;; esac
channel="${AGENT_ENV_CHANNEL:-stable}"
case "$channel" in
  stable|preview) ;;
  *)
    echo "Invalid AGENT_ENV_CHANNEL '$channel'; expected 'stable' or 'preview'." >&2
    exit 2
    ;;
esac
# Stage inside $HOME/.local/bin so execution works even on hosts with /tmp mounted noexec.
mkdir -p "$HOME/.local/bin"
tmp=$(mktemp -d "$HOME/.local/bin/.agent-env-install.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
trap 'exit 130' INT
trap 'exit 129' HUP
trap 'exit 143' TERM

api_cfg="$tmp/api.cfg"
cat > "$api_cfg" <<'EOF'
header = "Accept: application/vnd.github+json"
header = "X-GitHub-Api-Version: 2022-11-28"
header = "User-Agent: agent-env-installer"
EOF
token="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
if [ -n "$token" ]; then
  newline='
'
  case "$token" in
    *"$newline"*|*\"*|*\\*) ;;
    *) printf 'header = "Authorization: Bearer %s"\n' "$token" >> "$api_cfg" ;;
  esac
fi

pick_tag() {
  json_file="$1"
  if command -v jq >/dev/null 2>&1; then
    if [ "$channel" = "stable" ]; then
      jq -r '(if type == "array" then . else [.] end) | map(select(.draft == false and .prerelease == false and ((.tag_name // "") | test("^(v[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-([0-9a-f]{40}|[0-9a-f]{64}))$")))) | .[0].tag_name // empty' "$json_file" 2>/dev/null || true
    else
      jq -r '(if type == "array" then . else [.] end) | map(select(.draft == false and ((.tag_name // "") | test("^(v[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-([0-9a-f]{40}|[0-9a-f]{64}))$")))) | .[0].tag_name // empty' "$json_file" 2>/dev/null || true
    fi
    return
  fi
  if command -v python3 >/dev/null 2>&1; then
    python3 - "$json_file" "$channel" <<'PY' 2>/dev/null || true
import json, re, sys
data = json.load(open(sys.argv[1], "r", encoding="utf-8"))
items = data if isinstance(data, list) else ([data] if isinstance(data, dict) else [])
stable = sys.argv[2] == "stable"
for r in items:
    if not isinstance(r, dict) or r.get("draft") is not False:
        continue
    if stable and r.get("prerelease") is not False:
        continue
    tag = r.get("tag_name")
    if isinstance(tag, str) and re.fullmatch(r"v\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-(?:[0-9a-f]{40}|[0-9a-f]{64})", tag):
        print(tag)
        break
PY
    return
  fi
  if command -v node >/dev/null 2>&1; then
    node -e '
const fs = require("node:fs");
const data = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const items = Array.isArray(data) ? data : (data && typeof data === "object" ? [data] : []);
const stable = process.argv[2] === "stable";
const match = items.find((r) => r && r.draft === false && (!stable || r.prerelease === false) && typeof r.tag_name === "string" && /^(?:v\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-(?:[0-9a-f]{40}|[0-9a-f]{64}))$/.test(r.tag_name));
if (match) console.log(match.tag_name);
' "$json_file" "$channel" 2>/dev/null || true
    return
  fi
  # Minimal POSIX awk fallback when jq/python3/node are unavailable.
  awk -v stable="$([ "$channel" = "stable" ] && echo 1 || echo 0)" '
    function is_valid_tag(t) {
      if (t ~ /^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$/) return 1
      if (t ~ /^agent-env-[0-9a-f]+$/ && (length(t) == 50 || length(t) == 74)) return 1
      return 0
    }
    function flush() {
      if (is_valid_tag(tag) && draft == "false" && (!stable || pre == "false")) {
        print tag; exit 0
      }
      tag = ""; draft = ""; pre = ""
    }
    /"tag_name"[[:space:]]*:[[:space:]]*"(v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-[0-9a-f]+)"/ {
      if (tag != "") flush()
      s = $0; sub(/.*"tag_name"[[:space:]]*:[[:space:]]*"/, "", s); sub(/".*/, "", s)
      if (is_valid_tag(s)) tag = s
    }
    /"draft"[[:space:]]*:[[:space:]]*(true|false)/ {
      s = $0; sub(/.*"draft"[[:space:]]*:[[:space:]]*/, "", s); sub(/[^a-z].*/, "", s); draft = s
    }
    /"prerelease"[[:space:]]*:[[:space:]]*(true|false)/ {
      s = $0; sub(/.*"prerelease"[[:space:]]*:[[:space:]]*/, "", s); sub(/[^a-z].*/, "", s); pre = s
    }
    END { flush() }
  ' "$json_file" 2>/dev/null || true
}

tag=""
if [ "$channel" = "stable" ]; then
  if curl --proto '=https' --tlsv1.2 -fsSL -K "$api_cfg" -o "$tmp/latest.json" "https://api.github.com/repos/$repo/releases/latest" 2>/dev/null; then
    tag=$(pick_tag "$tmp/latest.json")
  fi
fi
case "$tag" in
  v[0-9]*.[0-9]*.[0-9]*|agent-env-*) ;;
  *)
    if ! curl --proto '=https' --tlsv1.2 -fsSL -K "$api_cfg" -o "$tmp/releases.json" "https://api.github.com/repos/$repo/releases?per_page=100"; then
      echo "Failed to query AgentEnv releases from github.com/$repo. Check network access (or repository visibility / GITHUB_TOKEN)." >&2
      exit 2
    fi
    tag=$(pick_tag "$tmp/releases.json")
    ;;
esac
case "$tag" in
  v[0-9]*.[0-9]*.[0-9]*|agent-env-*) ;;
  *)
    if [ "$channel" = "preview" ]; then
      echo "No successfully built AgentEnv release is published yet." >&2
    else
      echo "No stable AgentEnv release is published yet. Re-run with AGENT_ENV_CHANNEL=preview to install a preview prerelease." >&2
    fi
    exit 2
    ;;
esac

name="agent-env-$os-$arch"
base_url="https://github.com/$repo/releases/download/$tag"
curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/$name.sha256" "$base_url/$name.sha256"
curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/$name" "$base_url/$name"
expected=$(awk '{print $1; exit}' "$tmp/$name.sha256" | tr -d '\r')
if command -v shasum >/dev/null 2>&1; then actual=$(shasum -a 256 "$tmp/$name" | awk '{print $1}'); else actual=$(sha256sum "$tmp/$name" | awk '{print $1}'); fi
[ "${#expected}" -eq 64 ] && [ "$actual" = "$expected" ] || { echo "Release checksum mismatch" >&2; exit 2; }
chmod 755 "$tmp/$name"
# First prove the downloaded binary can actually execute (catches glibc/noexec/Gatekeeper failures cleanly).
if ! "$tmp/$name" version >/dev/null 2>"$tmp/probe.err"; then
  echo "Downloaded AgentEnv binary failed to execute:" >&2
  [ -s "$tmp/probe.err" ] && cat "$tmp/probe.err" >&2
  exit 2
fi
# Old releases predate self-install. Refuse them explicitly rather than
# executing an unknown subcommand or falling back to an unsafe installer.
# The protocol marker is advertised by the executable, not the branch script.
protocol=$("$tmp/$name" bootstrap-protocol 2>/dev/null) || protocol=
if [ "$protocol" != agent-env-bootstrap-1 ]; then
  echo "Release $tag predates the supported bootstrap protocol; no installation was changed. Use a compatible published release." >&2
  exit 2
fi
"$tmp/$name" self-install "$expected" --channel "$channel" --tag "$tag"
echo "Installed $HOME/.local/bin/agent-env ($tag)"
echo "Next: $HOME/.local/bin/agent-env machine apply"
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo 'Add $HOME/.local/bin to your shell PATH to use agent-env directly.';; esac
