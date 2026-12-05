#!/bin/sh
# Check clb's page in a real browser: a headless Chrome with its own empty profile clicks through
# the page like a person would, against the stand-in CLI (no real Claude session, no plan usage).
# Needs Google Chrome and Node 22+. Screenshots are left in target/tmp/browser-check/shots.
#
#   cargo build && sh tests/browser-check.sh
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
HOME_DIR="$ROOT/target/tmp/browser-check"
CLB="$ROOT/target/debug/clb"
TMUX_BIN=$(command -v tmux || echo /opt/homebrew/bin/tmux)

rm -rf "$HOME_DIR"
mkdir -p "$HOME_DIR/work/project-a" "$HOME_DIR/work/project-b" "$HOME_DIR/usage/claude"
NOW=$(date +%s)
printf '{"account":"claude","session":"s","seen":%s,"five_hour":{"pct":32,"resets_at":%s,"changed":%s},"seven_day":{"pct":74,"resets_at":%s,"changed":%s}}' \
  "$((NOW - 20))" "$((NOW + 1900))" "$((NOW - 20))" "$((NOW + 300000))" "$((NOW - 20))" > "$HOME_DIR/usage/claude/s.json"
cat > "$HOME_DIR/config.toml" <<CONFIG
claude_bin = "$ROOT/target/debug/fake-claude"
usage_dir = "$HOME_DIR/usage"
[[accounts]]
name = "main"
config_dir = ""
usage_key = "claude"
[[accounts]]
name = "second"
config_dir = "/fake/.claude-account-9"
usage_key = "claude-account-9"
CONFIG
chmod 600 "$HOME_DIR/config.toml"
export CLB_HOME="$HOME_DIR"

cleanup() {
  "$CLB" gui --stop >/dev/null 2>&1 || true
  "$CLB" close --all >/dev/null 2>&1 || true
  "$TMUX_BIN" -S "$HOME_DIR/run/tmux.sock" kill-server >/dev/null 2>&1 || true
}
trap cleanup EXIT

# A pretend home folder, so "Look for new accounts" finds exactly one (and never the real ones),
# and CLB_OPEN so that "Open in Terminal" opens nothing for real. claude9 is not logged in: it is
# not added by "Look for new accounts", and All accounts offers to log in to it. A new account's
# shell command goes into the pretend home's .zshrc (ZDOTDIR would point elsewhere).
mkdir -p "$HOME_DIR/home/.claude-account-7" "$HOME_DIR/home/.claude-account-9"
touch "$HOME_DIR/home/.claude-account-9/logged-out"
unset ZDOTDIR
HOME="$HOME_DIR/home" SHELL=/bin/zsh CLB_OPEN=/usr/bin/true "$CLB" gui -d --no-open >/dev/null
LINK=$(python3 -c "import json;d=json.load(open('$HOME_DIR/run/gui.json'));print('http://127.0.0.1:%s/#k=%s' % (d['port'], d['key']))")
node "$ROOT/tests/browser-check.mjs" "$LINK" "$HOME_DIR/work" "$HOME_DIR/shots"
