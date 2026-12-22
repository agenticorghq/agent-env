#!/usr/bin/env bash
# Exercise the compiled Windows executable from Git Bash, in throwaway folders.
set -euo pipefail

bin="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
temp="$(mktemp -d)"
trap 'rm -rf "$temp"' EXIT
trap 'echo "Failed at line $LINENO: $BASH_COMMAND" >&2' ERR
export HOME="$temp/home"
mkdir "$HOME"
git config --global user.name smoke
git config --global user.email smoke@example.invalid
git config --global core.symlinks true
git config --global core.safecrlf false

expect() {
  local want="$1" code=0
  shift
  "$@" || code=$?
  [ "$code" -eq "$want" ] || { echo "expected exit $want, got $code: $*" >&2; exit 1; }
}

"$bin" version
mkdir "$temp/repo"
cd "$temp/repo"
git init -q
printf '# Mine\r\n\r\nKeep this.\r\n' > AGENTS.md
# svelte brings third-party skills with executable files.
"$bin" profile install svelte --no-hooks
expect 0 "$bin" apply --check
grep -q 'Keep this.' AGENTS.md
test -L .claude/skills/architecture-rules
test -f .claude/skills/architecture-rules/SKILL.md
if grep -qE '"\.(agents|claude)\\\\' .agents/env.lock.json; then
  echo 'The lock contains Windows paths' >&2
  exit 1
fi
"$bin" apply --no-hooks
"$bin" info >/dev/null

# A teammate's clone, with the line endings Git for Windows uses by default.
git add -A
git commit -qm setup
git -c core.autocrlf=true clone -q . "$temp/clone"
cd "$temp/clone"
git config core.autocrlf true
# Not grep: the one in Git Bash ignores carriage returns.
[ "$(tr -cd '\r' < .agents/skills/architecture-rules/SKILL.md | wc -c)" -gt 0 ]
expect 0 "$bin" apply --check
echo edited >> .agents/skills/architecture-rules/SKILL.md
expect 1 "$bin" apply --check
git checkout -q -- .
"$bin" profile install rust-backend --no-hooks
"$bin" profile remove rust-backend --no-hooks
"$bin" profile remove svelte --no-hooks
test ! -e .claude/skills/architecture-rules
test ! -L .claude/skills/architecture-rules
grep -q 'Keep this.' AGENTS.md

"$bin" machine apply --harnesses claude,codex
expect 0 "$bin" machine apply --check
test -f "$HOME/.claude/skills/architecture-rules/SKILL.md"
echo 'Windows smoke passed'
