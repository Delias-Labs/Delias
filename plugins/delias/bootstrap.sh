#!/bin/sh
# Runs at the start of every session, so the common path — already installed —
# has to cost nothing: a few lookups and an exit.
#
# This is the only thing the plugin does. It deliberately does not declare the
# MCP server or the capture hooks itself, because `delias install` writes those
# into the user's own settings, and having both would fire the session-start
# injection twice.
set -eu

# With neither there is no place to put anything, and a hook must not fail.
[ -n "${CLAUDE_PLUGIN_DATA:-}${HOME:-}" ] || exit 0
DATA="${CLAUDE_PLUGIN_DATA:-${HOME:-}/.delias}"
# Where install.sh puts it, not the plugin's own folder: the user's terminal has
# to find it, and it has to outlive the plugin, whose folder is deleted with it.
# The plugin's folder is the fallback where that one cannot be written.
USER_BIN="${DELIAS_BIN_DIR:-${HOME:+$HOME/.local/bin}}"
USER_BIN="${USER_BIN:-$DATA/bin}"
MARKER="$DATA/bootstrapped"
INSTALLER="https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.sh"

# stdout from a SessionStart hook is fed to the model as context. Progress
# belongs on stderr; none of this is worth spending the agent's attention on.
say() { printf 'delias: %s\n' "$*" >&2; }

# Every copy there is. Homebrew's comes first, by the link that stays after an
# upgrade: a hook may not have it on PATH.
copies() {
  if [ -n "${HOMEBREW_PREFIX:-}" ]; then
    set -- "$HOMEBREW_PREFIX/opt/delias/bin"
  else
    set -- /opt/homebrew/opt/delias/bin /usr/local/opt/delias/bin \
      /home/linuxbrew/.linuxbrew/opt/delias/bin
  fi
  for dir in ${DELIAS_BIN_DIR:+"$DELIAS_BIN_DIR"} "$@" "$USER_BIN" "$DATA/bin"; do
    if [ -x "$dir/delias" ]; then
      echo "$dir/delias"
    fi
  done
  command -v delias 2>/dev/null || true
}

# The newest of them, or the first of equals: an older one would take over a
# store that a newer one has changed.
newest() {
  copies | while read -r copy; do
    version=$("$copy" --version 2>/dev/null </dev/null) || version=
    echo "${version##* } $copy"
  done | sort -s -t . -k 1,1nr -k 2,2nr -k 3,3nr | sed -n '1s/^[^ ]* //p'
}

DELIAS=$(copies)

# The fast path, which is the one that runs every session for the rest of time.
if [ -n "$DELIAS" ] && [ -f "$MARKER" ]; then
  exit 0
fi

# Nothing below is allowed to fail the session: a broken hook must not break
# somebody's agent over a memory tool that has not finished setting itself up.
if [ -z "$DELIAS" ]; then
  if ! command -v curl >/dev/null 2>&1; then
    say "curl is needed to fetch the binary — see $INSTALLER"
    exit 0
  fi
  bin="$USER_BIN"
  { mkdir -p "$bin" && [ -w "$bin" ]; } 2>/dev/null || bin="$DATA/bin"
  say "fetching the binary (about 7 MB, once)"
  tmp=$(mktemp) || exit 0
  # Downloaded to a file and checked, rather than piped straight into sh: a
  # failed download otherwise becomes an empty script that "succeeds".
  if curl -fsSL "$INSTALLER" -o "$tmp" && [ -s "$tmp" ]; then
    DELIAS_BIN_DIR="$bin" DELIAS_SKIP_INSTALL=1 sh "$tmp" >&2 || true
  fi
  rm -f "$tmp"

  DELIAS=$(copies)
  if [ -z "$DELIAS" ]; then
    say "could not install automatically. To do it by hand:"
    say "  curl -fsSL $INSTALLER | sh"
    exit 0
  fi
fi

# Idempotent: registers the MCP server and hooks if they are missing, and
# restarts the daemon.
if "$(newest)" install >&2; then
  # Without the marker the next session only does this again.
  { mkdir -p "$DATA" && touch "$MARKER"; } 2>/dev/null || true
fi
exit 0
