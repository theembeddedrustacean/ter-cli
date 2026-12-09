#!/bin/sh
# Install ter, the command line tool for TER Learn, from its newest
# release on GitHub. Needs no Rust:
#
#   curl -fsSL https://raw.githubusercontent.com/theembeddedrustacean/ter-cli/main/install.sh | sh
#
# It downloads the archive for this machine, checks it against the
# release's SHA-256 file, and puts ter in ~/.ter/bin. It needs no sudo and
# changes no shell configuration file: when ~/.ter/bin is not on your
# PATH, it prints the line to add.
#
# Settings, all optional:
#   TER_VERSION       the release to install (0.1.15), not the newest
#   TER_INSTALL_DIR   where ter goes, not ~/.ter/bin
#   TER_RELEASES_URL  where the releases are, not
#                     https://github.com/theembeddedrustacean/ter-cli/releases

set -eu

RELEASES="${TER_RELEASES_URL:-https://github.com/theembeddedrustacean/ter-cli/releases}"
RELEASES="${RELEASES%/}"
CARGO_LINE="cargo +stable install ter-cli --locked"

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'ter install: %s\n' "$*" >&2
    exit 1
}

# No release to download: say why, then the way that always works.
no_release() {
    printf 'ter install: %s\n' "$*" >&2
    printf '%s\n' "" \
        "There is no ready-made ter to download here. Install it with Rust instead:" \
        "  1. Get Rust from https://rustup.rs, then open a new terminal." \
        "  2. Run: $CARGO_LINE" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

# The release target of this machine.
target() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux) os=unknown-linux-musl ;;
        Darwin)
            os=apple-darwin
            # A shell under Rosetta says x86_64 on Apple silicon.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
                arch=arm64
            fi
            ;;
        MINGW* | MSYS* | CYGWIN* | Windows_NT)
            die "this is Windows: in PowerShell, run
    powershell -ExecutionPolicy Bypass -c \"irm https://raw.githubusercontent.com/theembeddedrustacean/ter-cli/main/install.ps1 | iex\""
            ;;
        *) die "there is no prebuilt ter for $os. With Rust installed (https://rustup.rs), run: $CARGO_LINE" ;;
    esac
    case "$arch" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) die "there is no prebuilt ter for $arch. With Rust installed (https://rustup.rs), run: $CARGO_LINE" ;;
    esac
    printf '%s-%s\n' "$arch" "$os"
}

# Download $1 to the file $2.
download() {
    if has curl; then
        curl --proto '=https,http' -fsSL --retry 2 -o "$2" "$1"
    else
        wget -q -O "$2" "$1"
    fi
}

# The newest release's version, from where GitHub's "latest" redirects
# to: .../releases/tag/v0.1.15.
newest() {
    if has curl; then
        url="$(curl --proto '=https,http' -fsSLI -o /dev/null -w '%{url_effective}' "$RELEASES/latest")" || return 1
    else
        url="$(wget -S --spider "$RELEASES/latest" 2>&1 | sed -n 's/^ *[Ll]ocation: *//p' | tail -n 1 | tr -d '\r')"
    fi
    tag="${url##*/}"
    case "$tag" in
        v[0-9]*) printf '%s\n' "${tag#v}" ;;
        *) return 1 ;;
    esac
}

sha256() {
    if has sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif has shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    elif has openssl; then
        openssl dgst -sha256 -r "$1" | cut -d ' ' -f 1
    else
        die "found no sha256sum, shasum or openssl to check the download with"
    fi
}

main() {
    has uname || die "needs uname"
    has tar || die "needs tar"
    has curl || has wget || die "needs curl or wget"

    target="$(target)"
    if [ -n "${TER_VERSION:-}" ]; then
        version="${TER_VERSION#v}"
        from="$RELEASES/download/v$version"
    else
        version="$(newest)" || no_release "could not find the newest release at $RELEASES/latest"
        from="$RELEASES/latest/download"
    fi
    asset="ter-$version-$target.tar.gz"
    dir="${TER_INSTALL_DIR:-$HOME/.ter/bin}"

    tmp="$(mktemp -d 2>/dev/null || mktemp -d -t ter-install)"
    trap 'rm -rf "$tmp"' EXIT INT TERM

    say "Downloading $from/$asset"
    download "$from/$asset" "$tmp/$asset" || no_release "could not download $from/$asset"
    download "$from/$asset.sha256" "$tmp/$asset.sha256" || no_release "could not download $from/$asset.sha256"

    want="$(cut -d ' ' -f 1 <"$tmp/$asset.sha256" | tr 'A-F' 'a-f')"
    named="$(awk '{print $2}' <"$tmp/$asset.sha256" | sed 's/^\*//')"
    got="$(sha256 "$tmp/$asset")"
    if [ -n "$named" ] && [ "$named" != "$asset" ]; then
        die "refused: the checksum file is for $named, not $asset. Nothing was installed."
    fi
    if [ "${#want}" -ne 64 ] || [ "$got" != "$want" ]; then
        die "refused: $asset is not the file the release lists (SHA-256 $got, the release says $want). Nothing was installed."
    fi
    say "Checked its SHA-256: $got"

    tar -xzf "$tmp/$asset" -C "$tmp"
    new="$tmp/ter-$version-$target/ter"
    [ -f "$new" ] || die "$asset holds no ter-$version-$target/ter. Nothing was installed."
    chmod 755 "$new"
    said="$("$new" --version 2>/dev/null || true)"
    case "$said" in
        "ter $version" | "ter $version "*) ;;
        *) die "the downloaded ter does not run here as ter $version (it says: ${said:-nothing}). Nothing was installed." ;;
    esac

    mkdir -p "$dir"
    cp "$new" "$dir/ter.new.$$"
    mv -f "$dir/ter.new.$$" "$dir/ter"
    printf '{"installed_by": "install.sh", "version": "%s", "target": "%s"}\n' "$version" "$target" >"$dir/.ter-install.json"
    say "Installed ter $version at $dir/ter"
    say "Wrote $dir/.ter-install.json, so \`ter self-update\` updates ter from the releases too."

    case ":$PATH:" in
        *":$dir:"*)
            found="$(command -v ter || true)"
            if [ -n "$found" ] && [ "$found" != "$dir/ter" ]; then
                say ""
                say "Your shell finds another ter first: $found"
                say "Remove it (for a ter cargo installed: cargo uninstall ter-cli), or put $dir earlier on your PATH."
            fi
            ;;
        *)
            case "${SHELL:-}" in
                */zsh) rc="$HOME/.zshrc" line="export PATH=\"$dir:\$PATH\"" ;;
                */fish) rc="$HOME/.config/fish/config.fish" line="fish_add_path \"$dir\"" ;;
                */bash)
                    if [ "$(uname -s)" = Darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi
                    line="export PATH=\"$dir:\$PATH\""
                    ;;
                *) rc="$HOME/.profile" line="export PATH=\"$dir:\$PATH\"" ;;
            esac
            say ""
            say "$dir is not on your PATH. Nothing was changed in your shell configuration."
            say "To find ter in new terminals, add this line to $rc:"
            say ""
            say "    $line"
            say ""
            say "Until then, run it as $dir/ter"
            ;;
    esac
    say ""
    say "Next: ter login"
}

main "$@"
