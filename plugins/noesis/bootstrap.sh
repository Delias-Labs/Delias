#!/bin/sh
# Runs at the start of every session, so the common path — already installed —
# has to cost nothing: two lookups and an exit.
#
# This is the only thing the plugin does. It deliberately does not declare the
# MCP server or the capture hooks itself, because `noesis install` writes those
# into the user's own settings, and having both would fire the session-start
# injection twice.
set -eu

DATA="${CLAUDE_PLUGIN_DATA:-$HOME/.noesis}"
BIN_DIR="$DATA/bin"
MARKER="$DATA/bootstrapped"
INSTALLER="https://raw.githubusercontent.com/lexaisnotdead/Noesis/main/install.sh"

# stdout from a SessionStart hook is fed to the model as context. Progress
# belongs on stderr; none of this is worth spending the agent's attention on.
say() { printf 'noesis: %s\n' "$*" >&2; }

find_noesis() {
  if [ -x "$BIN_DIR/noesis" ]; then
    echo "$BIN_DIR/noesis"
  else
    command -v noesis 2>/dev/null
  fi
}

NOESIS=$(find_noesis || true)

# The fast path, which is the one that runs every session for the rest of time.
if [ -n "$NOESIS" ] && [ -f "$MARKER" ]; then
  exit 0
fi

# Nothing below is allowed to fail the session: a broken hook must not break
# somebody's agent over a memory tool that has not finished setting itself up.
if [ -z "$NOESIS" ]; then
  if ! command -v curl >/dev/null 2>&1; then
    say "curl is needed to fetch the binary — see $INSTALLER"
    exit 0
  fi
  say "fetching the binary (3 MB download, once)"
  tmp=$(mktemp) || exit 0
  # Downloaded to a file and checked, rather than piped straight into sh: a
  # failed download otherwise becomes an empty script that "succeeds".
  if curl -fsSL "$INSTALLER" -o "$tmp" && [ -s "$tmp" ]; then
    NOESIS_BIN_DIR="$BIN_DIR" NOESIS_SKIP_INSTALL=1 sh "$tmp" >&2 || true
  fi
  rm -f "$tmp"

  NOESIS=$(find_noesis || true)
  if [ -z "$NOESIS" ]; then
    say "could not install automatically. To do it by hand:"
    say "  curl -fsSL $INSTALLER | sh"
    exit 0
  fi
fi

# Idempotent: registers the MCP server and hooks if they are missing, starts
# the daemon if it is down, leaves everything alone if not.
if "$NOESIS" install >&2; then
  mkdir -p "$DATA"
  : > "$MARKER"
fi
exit 0
