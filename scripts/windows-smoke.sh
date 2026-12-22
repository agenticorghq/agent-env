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
cp AGENTS.md "$temp/AGENTS.before"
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
test -f "$HOME/.claude/skills/grill-me/SKILL.md"

# A skill with executable scripts keeps its lock entry when something else changes, and a skill
# written with CRLF installs and uninstalls cleanly.
cd "$temp/repo"
"$bin" profile remove svelte --no-hooks
cmp AGENTS.md "$temp/AGENTS.before"
script_entry() { grep -A 4 'pdf/scripts/extract_form_structure.py"' .agents/env.lock.json; }
"$bin" skill install anthropics/skills --skill pdf
before="$(script_entry)"
"$bin" catalog create --stdin <<'EOF'
{"schema":1,"skills":{"crlf-demo":{"policy":"auto","files":{"SKILL.md":"---\nname: crlf-demo\ndescription: Demo\n---\nDemo\n","run.bat":"@echo off\r\necho hi\r\n"}}}}
EOF
"$bin" skill install crlf-demo
[ "$(script_entry)" = "$before" ]
expect 0 "$bin" apply --check
"$bin" skill remove crlf-demo
"$bin" skill remove pdf
test ! -e .agents/skills/crlf-demo
cmp AGENTS.md "$temp/AGENTS.before"
echo 'Windows smoke passed'
