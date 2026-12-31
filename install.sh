#!/bin/sh
# Delias installer.
#
#   curl -fsSL https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.sh | sh
#
# Fetches one binary and runs `delias install`. There is no runtime to
# set up, nothing to compile and no package manager involved — which is the
# entire point, so this script stays small enough to read before piping it to a
# shell.
set -eu

REPO="${DELIAS_REPO:-Delias-Labs/Delias}"
VERSION="${DELIAS_VERSION:-latest}"

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# --- what are we running on -------------------------------------------------

# Git Bash and its like, where the installer for Windows does the work.
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    # Fetched here: curl goes through HTTPS_PROXY, and Windows' own PowerShell does not.
    curl -fsSL "https://raw.githubusercontent.com/$REPO/main/install.ps1" |
      powershell.exe -NoProfile -ExecutionPolicy Bypass -Command 'iex ([Console]::In.ReadToEnd())'
    exit ;;
esac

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
  if [ -n "${DELIAS_BIN_DIR:-}" ]; then echo "$DELIAS_BIN_DIR"; return; fi
  if mkdir -p "$HOME/.local/bin" 2>/dev/null && [ -w "$HOME/.local/bin" ]; then
    echo "$HOME/.local/bin"; return
  fi
  die "cannot write to \$HOME/.local/bin — set DELIAS_BIN_DIR to somewhere writable"
}

# --- do it ------------------------------------------------------------------

TARGET=$(target)
BIN=$(bin_dir)
ASSET="delias-$TARGET.tar.gz"

# DELIAS_BASE_URL points the download somewhere else — an internal mirror, or
# a local directory while testing this script.
if [ -n "${DELIAS_BASE_URL:-}" ]; then
  BASE="$DELIAS_BASE_URL"
elif [ "$VERSION" = latest ]; then
  BASE="https://github.com/$REPO/releases/latest/download"
else
  BASE="https://github.com/$REPO/releases/download/$VERSION"
fi

TMP=$(mktemp -d)
# Runs on every exit path but the `exec` at the end, including the failure ones.
trap 'rm -rf "$TMP"' EXIT INT TERM

say "· downloading delias ($TARGET)"
fetch "$BASE/$ASSET" "$TMP/$ASSET" || die "could not download $BASE/$ASSET"

# Checksums are published beside every asset. A missing one is worth saying out
# loud rather than passing over in silence — this script installs software.
# Known limit: the checksum comes from the same release as the file, and so does
# this script, so neither guards against someone who can replace release assets.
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
[ -f "$TMP/delias" ] || die "archive did not contain a delias binary"

chmod +x "$TMP/delias"
mkdir -p "$BIN" || die "cannot make $BIN"
# Replacing a running binary fails on some systems; moving the old one aside
# does not.
[ -f "$BIN/delias" ] && mv "$BIN/delias" "$BIN/delias.old" 2>/dev/null || true
mv "$TMP/delias" "$BIN/delias"
rm -f "$BIN/delias.old" 2>/dev/null || true
say "· installed $("$BIN/delias" --version 2>/dev/null || echo delias) to $BIN"

case ":$PATH:" in
  *":$BIN:"*) ;;
  *)
    say ""
    say "  $BIN is not on your PATH. Add it:"
    # The file a new terminal reads, which differs by shell.
    case "${SHELL:-}" in
      */zsh)  rc='~/.zshrc' ;;
      */bash)
        rc='~/.bashrc'
        # A terminal on a Mac reads only the first of these that exists, so a
        # new one would hide the user's own.
        if [ "$(uname -s)" = Darwin ]; then
          rc='~/.bash_profile'
          for f in .profile .bash_login .bash_profile; do
            [ -f "$HOME/$f" ] && rc="~/$f"
          done
        fi ;;
      *)      rc='~/.profile' ;;
    esac
    case "${SHELL:-}" in
      */fish) say "    fish_add_path $BIN" ;;
      *)      say "    echo 'export PATH=\"$BIN:\$PATH\"' >> $rc" ;;
    esac
    say ""
    ;;
esac

# Registers the MCP server and hooks, starts the daemon, finds a model, and
# offers to distil the sessions already on this machine.
#
# Skipped when something else is going to do it — the plugin bootstrap runs
# this script only to place the binary, then calls install itself.
[ -n "${DELIAS_SKIP_INSTALL:-}" ] && exit 0
rm -rf "$TMP"
# Piped into sh, this script's stdin is the pipe, so install could ask
# nothing. Its questions go to the terminal when there is one.
if (exec </dev/tty) 2>/dev/null; then exec "$BIN/delias" install </dev/tty; fi
exec "$BIN/delias" install
