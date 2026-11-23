#!/bin/sh
# Noesis installer.
#
#   curl -fsSL https://raw.githubusercontent.com/lexaisnotdead/Noesis/main/install.sh | sh
#
# Fetches one binary and runs `noesis install`. There is no runtime to
# set up, nothing to compile and no package manager involved — which is the
# entire point, so this script stays small enough to read before piping it to a
# shell.
set -eu

REPO="${NOESIS_REPO:-lexaisnotdead/Noesis}"
VERSION="${NOESIS_VERSION:-latest}"

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# --- what are we running on -------------------------------------------------

target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os/$arch" in
    Darwin/arm64)          echo aarch64-apple-darwin ;;
    Darwin/x86_64)         echo x86_64-apple-darwin ;;
    Linux/x86_64|Linux/amd64)  echo x86_64-unknown-linux-musl ;;
    Linux/aarch64|Linux/arm64) echo aarch64-unknown-linux-musl ;;
    *) die "no prebuilt binary for $os/$arch — build from source: cargo install --git https://github.com/$REPO" ;;
  esac
}

# --- fetching ---------------------------------------------------------------

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -qO "$2" "$1"; }
else
  die "need curl or wget"
fi

# Whichever of the two spellings this machine has.
if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
  sha256() { echo ""; }
fi

# --- where it goes ----------------------------------------------------------
#
# Never sudo. A memory tool asking for root during install would be a bad
# first impression and is not needed for a single binary in the user's own
# directory.

bin_dir() {
  if [ -n "${NOESIS_BIN_DIR:-}" ]; then echo "$NOESIS_BIN_DIR"; return; fi
  if [ -d "$HOME/.local/bin" ] || mkdir -p "$HOME/.local/bin" 2>/dev/null; then
    echo "$HOME/.local/bin"; return
  fi
  die "cannot write to \$HOME/.local/bin — set NOESIS_BIN_DIR to somewhere writable"
}

# --- do it ------------------------------------------------------------------

TARGET=$(target)
BIN=$(bin_dir)
ASSET="noesis-$TARGET.tar.gz"

# NOESIS_BASE_URL points the download somewhere else — an internal mirror, or
# a local directory while testing this script.
if [ -n "${NOESIS_BASE_URL:-}" ]; then
  BASE="$NOESIS_BASE_URL"
elif [ "$VERSION" = latest ]; then
  BASE="https://github.com/$REPO/releases/latest/download"
else
  BASE="https://github.com/$REPO/releases/download/$VERSION"
fi

TMP=$(mktemp -d)
# Runs on every exit path, including the failure ones.
trap 'rm -rf "$TMP"' EXIT INT TERM

say "· downloading noesis ($TARGET)"
fetch "$BASE/$ASSET" "$TMP/$ASSET" || die "could not download $BASE/$ASSET"

# Checksums are published beside every asset. A missing one is worth saying out
# loud rather than passing over in silence — this script installs software.
if fetch "$BASE/$ASSET.sha256" "$TMP/$ASSET.sha256" 2>/dev/null; then
  want=$(cut -d' ' -f1 <"$TMP/$ASSET.sha256")
  got=$(sha256 "$TMP/$ASSET")
  if [ -z "$got" ]; then
    say "· no sha256 tool on this machine, skipping checksum"
  elif [ "$want" != "$got" ]; then
    die "checksum mismatch: expected $want, got $got"
  else
    say "· checksum ok"
  fi
else
  say "· warning: no published checksum for $ASSET"
fi

tar -xzf "$TMP/$ASSET" -C "$TMP" || die "could not unpack $ASSET"
[ -f "$TMP/noesis" ] || die "archive did not contain a noesis binary"

chmod +x "$TMP/noesis"
# Replacing a running binary fails on some systems; moving the old one aside
# does not.
[ -f "$BIN/noesis" ] && mv "$BIN/noesis" "$BIN/noesis.old" 2>/dev/null || true
mv "$TMP/noesis" "$BIN/noesis"
rm -f "$BIN/noesis.old" 2>/dev/null || true
say "· installed $("$BIN/noesis" --version 2>/dev/null || echo noesis) to $BIN"

case ":$PATH:" in
  *":$BIN:"*) ;;
  *)
    say ""
    say "  $BIN is not on your PATH. Add it:"
    say "    echo 'export PATH=\"$BIN:\$PATH\"' >> ~/.profile"
    say ""
    ;;
esac

# Registers the MCP server and hooks, starts the daemon, finds a model, and
# offers to distil the sessions already on this machine.
#
# Skipped when something else is going to do it — the plugin bootstrap runs
# this script only to place the binary, then calls install itself.
[ -n "${NOESIS_SKIP_INSTALL:-}" ] && exit 0
# Piped into sh, this script's stdin is the pipe, so install could ask
# nothing. Its questions go to the terminal when there is one.
if (exec </dev/tty) 2>/dev/null; then exec "$BIN/noesis" install </dev/tty; fi
exec "$BIN/noesis" install
