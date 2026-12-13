#!/bin/sh
# Installs or updates Swoop on Linux and macOS, for the current user and without root.
#   curl -fsSL https://github.com/Malik-Zain-555/swoop/releases/latest/download/install.sh | sh
# Remove it again with:  ... | sh -s -- --uninstall
set -eu

from="${SWOOP_FROM:-https://github.com/Malik-Zain-555/swoop/releases/latest/download}"
bin="$HOME/.local/bin"
share="${XDG_DATA_HOME:-$HOME/.local/share}"

say() { printf '%s\n' "$*"; }
fail() { say "Swoop: $*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

mac_folder() {
    if [ -d /Applications/Swoop.app ] || [ -w /Applications ]; then say /Applications; else say "$HOME/Applications"; fi
}

uninstall() {
    if [ "$(uname -s)" = Darwin ]; then
        rm -rf "$(mac_folder)/Swoop.app"
    else
        rm -f "$bin/swoop" "$bin/hyper-dl" "$share/applications/swoop.desktop" "$share/icons/hicolor/256x256/apps/swoop.png"
    fi
    say "Swoop is removed. Your downloads and settings are still there."
}

get() { curl -fL --retry 3 --proto-default https -sS -o "$tmp/$1" "$from/$1" || fail "could not download $1"; }

# The release lists the hash of every file, so a broken download is noticed.
check() {
    want=$(awk -v f="$1" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS.txt")
    if has sha256sum; then got=$(sha256sum "$tmp/$1"); else got=$(shasum -a 256 "$tmp/$1"); fi
    [ -n "$want" ] && [ "${got%% *}" = "$want" ] || fail "$1 is damaged, please try again"
}

helpers() {
    missing=""
    for t in ffmpeg yt-dlp; do has "$t" || missing="$missing $t"; done
    [ -n "$missing" ] || return 0
    if has brew; then how="brew install"
    elif has apt-get; then how="sudo apt install"
    elif has dnf; then how="sudo dnf install"
    elif has pacman; then how="sudo pacman -S"
    elif has zypper; then how="sudo zypper install"
    elif has apk; then how="sudo apk add"
    else how="Install"; fi
    say "" "Swoop also needs these. Run:" "    $how$missing"
}

main() {
    [ "${1:-}" != --uninstall ] || { uninstall; return; }
    has curl || fail "curl is needed"
    [ "$(id -u)" != 0 ] || [ -n "${SWOOP_AS_ROOT:-}" ] || fail "run this without sudo, it installs for you only"
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    case "$(uname -s)-$(uname -m)" in
        Darwin-*) file=Swoop-mac.zip ;;
        Linux-x86_64 | Linux-amd64) file=swoop-linux-x86_64.tar.gz ;;
        Linux-aarch64 | Linux-arm64) file=swoop-linux-aarch64.tar.gz ;;
        *) fail "there is no build for $(uname -s) on $(uname -m)" ;;
    esac
    say "Downloading Swoop"
    get SHA256SUMS.txt
    get "$file"
    check "$file"

    if [ "$(uname -s)" = Darwin ]; then
        to=$(mac_folder)
        mkdir -p "$to"
        ditto -x -k "$tmp/$file" "$tmp/app"
        rm -rf "$to/Swoop.app"
        ditto "$tmp/app/Swoop.app" "$to/Swoop.app"
        say "Swoop is in $to. Open it from Launchpad or Spotlight."
    else
        mkdir -p "$tmp/app" "$bin" "$share/applications" "$share/icons/hicolor/256x256/apps"
        tar xzf "$tmp/$file" -C "$tmp/app"
        # install replaces the file instead of writing into it, so this works while Swoop is running.
        install -m 755 "$tmp/app/swoop" "$tmp/app/hyper-dl" "$bin/"
        install -m 644 "$tmp/app/swoop.png" "$share/icons/hicolor/256x256/apps/"
        sed "s|^Exec=swoop|Exec=\"$bin/swoop\"|" "$tmp/app/swoop.desktop" > "$share/applications/swoop.desktop"
        ! has update-desktop-database || update-desktop-database "$share/applications" 2>/dev/null || true
        say "Swoop is installed. Open it from your app menu, or run: $bin/swoop"
    fi
    helpers
}

# Everything is in functions, so that half a download does nothing.
main "$@"
