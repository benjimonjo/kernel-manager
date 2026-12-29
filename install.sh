#!/usr/bin/env bash
# Kernel Manager installer for Fedora (Asahi Remix).
#
#   ./install.sh              download build tools + crates, build, install, add to the app menu
#   ./install.sh --uninstall  remove everything this script installed
#
# Run it as your normal user; it asks for sudo only for the system-wide steps.
#
# Where the source comes from:
#   - the folder this script is in, if it contains Cargo.toml
#   - otherwise a git repository given as KM_REPO=<url> (cloned to a temp dir)
#
# Packaging/testing: DESTDIR=/some/dir installs into that dir without sudo
# and skips installing dependencies.
set -euo pipefail

APP_ID="io.github.local.KernelManager"
PREFIX="${PREFIX:-/usr/local}"
DESTDIR="${DESTDIR:-}"

BIN="$PREFIX/bin/kernel-manager"
DESKTOP="$PREFIX/share/applications/$APP_ID.desktop"
ICON="$PREFIX/share/icons/hicolor/scalable/apps/$APP_ID.svg"
POLICY="/usr/share/polkit-1/actions/$APP_ID.policy"   # polkit only reads this location

BUILD_DEPS=(cargo rust gcc pkgconf-pkg-config gtk4-devel libadwaita-devel)

say()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

if [[ -n "$DESTDIR" ]]; then
    SUDO=()
elif [[ $EUID -eq 0 ]]; then
    die "Run this as your normal user, not root. It uses sudo where needed."
else
    command -v sudo >/dev/null || die "sudo is required."
    SUDO=(sudo)
fi

refresh_menus() {
    [[ -n "$DESTDIR" ]] && return 0
    command -v update-desktop-database >/dev/null && "${SUDO[@]}" update-desktop-database -q "$PREFIX/share/applications" || true
    command -v gtk-update-icon-cache >/dev/null && "${SUDO[@]}" gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" || true
    # KDE Plasma rebuilds its menu cache from this (runs as you, not root)
    command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
}

uninstall() {
    say "Removing Kernel Manager"
    "${SUDO[@]}" rm -fv "$DESTDIR$BIN" "$DESTDIR$DESKTOP" "$DESTDIR$ICON" "$DESTDIR$POLICY"
    refresh_menus
    say "Done. Build tools (gtk4-devel, libadwaita-devel, cargo) were left installed."
}

case "${1:-}" in
    --uninstall|-u) uninstall; exit 0 ;;
    --help|-h) sed -n '2,15p' "$0"; exit 0 ;;
    "") ;;
    *) die "Unknown option: $1 (try --help)" ;;
esac

command -v dnf >/dev/null || die "This installer is for Fedora (dnf not found)."

# ---------------------------------------------------------------- source
SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ ! -f "$SRC/Cargo.toml" ]]; then
    [[ -n "${KM_REPO:-}" ]] || die "No Cargo.toml next to this script. Set KM_REPO=<git url> to download the source."
    command -v git >/dev/null || "${SUDO[@]}" dnf install -y git
    TMP="$(mktemp -d)"
    trap 'rm -rf "$TMP"' EXIT
    say "Downloading source from $KM_REPO"
    git clone --depth 1 "$KM_REPO" "$TMP/src"
    SRC="$TMP/src"
fi

# ---------------------------------------------------------------- build deps
if [[ -z "$DESTDIR" ]]; then
    missing=()
    for p in "${BUILD_DEPS[@]}"; do
        rpm -q --whatprovides "$p" >/dev/null 2>&1 || missing+=("$p")
    done
    if ((${#missing[@]})); then
        say "Installing build tools: ${missing[*]}"
        "${SUDO[@]}" dnf install -y "${missing[@]}"
    else
        say "Build tools already installed"
    fi
fi

# ---------------------------------------------------------------- build
say "Building (downloads Rust crates on first run)"
lock=()
[[ -f "$SRC/Cargo.lock" ]] && lock=(--locked)
cargo build --release "${lock[@]}" --manifest-path "$SRC/Cargo.toml"

# ---------------------------------------------------------------- install
say "Installing to $DESTDIR$PREFIX"
"${SUDO[@]}" install -Dm755 "$SRC/target/release/kernel-manager"                 "$DESTDIR$BIN"
"${SUDO[@]}" install -Dm644 "$SRC/packaging/$APP_ID.desktop"                      "$DESTDIR$DESKTOP"
"${SUDO[@]}" install -Dm644 "$SRC/packaging/$APP_ID.svg"                          "$DESTDIR$ICON"
if [[ "$PREFIX" == /usr/local ]]; then
    "${SUDO[@]}" install -Dm644 "$SRC/packaging/$APP_ID.policy"                   "$DESTDIR$POLICY"
else
    # the policy file hard-codes /usr/local/bin; point it at the real path
    tmp_policy="$(mktemp)"
    sed "s|/usr/local/bin/kernel-manager|$BIN|" "$SRC/packaging/$APP_ID.policy" > "$tmp_policy"
    "${SUDO[@]}" install -Dm644 "$tmp_policy" "$DESTDIR$POLICY"
    rm -f "$tmp_policy"
fi
refresh_menus

say "Installed. Open \"Kernel Manager\" from your app menu, or run: kernel-manager"
