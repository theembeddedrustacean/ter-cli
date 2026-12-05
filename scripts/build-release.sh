#!/usr/bin/env bash
# Build ter's release archives on this machine, for the targets it can
# build, into dist/ (git-ignored). See RELEASING.md.
#
#   scripts/build-release.sh <version>             every target this machine builds
#   scripts/build-release.sh <version> <target>... only these
#
# <version> must be the workspace version in Cargo.toml. For each target
# it writes dist/ter-<version>-<target>.tar.gz (.zip for Windows) and
# dist/<archive>.sha256 (what sha256sum prints). An archive holds the
# folder ter-<version>-<target>, with ter (ter.exe), README.md and the two
# licenses.
#
# Which machine builds which target:
#
#   macOS          aarch64-apple-darwin, x86_64-apple-darwin, with cargo
#                  (serialport links Apple's IOKit, so only a Mac links them)
#   Linux          x86_64-unknown-linux-musl, aarch64-unknown-linux-musl,
#                  with cargo-zigbuild and zig (TLS has C code in it, and
#                  zig is a C compiler for musl on both architectures);
#                  x86_64-pc-windows-msvc with cargo-xwin and LLVM (clang-cl)
#   Windows        x86_64-pc-windows-msvc, with cargo (in Git Bash), if the
#                  Linux machine cannot
#
# The Linux binaries are static (musl): they run on any distribution and
# need no libudev or OpenSSL. The script checks that, and runs every
# binary this machine can run to see that it says `ter <version>`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

ALL=(
    x86_64-unknown-linux-musl
    aarch64-unknown-linux-musl
    aarch64-apple-darwin
    x86_64-apple-darwin
    x86_64-pc-windows-msvc
)

usage() {
    echo "usage: scripts/build-release.sh <version> [<target>...]" >&2
    echo "targets: ${ALL[*]}" >&2
    exit 2
}

[[ $# -ge 1 ]] || usage
version="${1#v}"
shift
workspace="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
if [[ "$version" != "$workspace" ]]; then
    echo "build-release: the workspace is at $workspace, not $version: set the version first" >&2
    exit 2
fi
if [[ -n "$(git status --porcelain --untracked-files=no 2>/dev/null)" ]]; then
    echo "build-release: note: the work tree has uncommitted changes, and they are built in" >&2
fi

case "$(uname -s)" in
    Darwin) host=macos ;;
    Linux) host=linux ;;
    MINGW* | MSYS* | CYGWIN*) host=windows ;;
    *) host=other ;;
esac
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) arch="$(uname -m)" ;;
esac

if [[ $# -gt 0 ]]; then
    targets=("$@")
    named=1
else
    targets=("${ALL[@]}")
    named=0
fi

has() {
    command -v "$1" >/dev/null 2>&1
}

# How this machine builds $1: a cargo command, or "skip:<why>".
builder() {
    case "$host:$1" in
        macos:*-apple-darwin) echo "cargo build" ;;
        linux:*-unknown-linux-musl)
            if ! has cargo-zigbuild; then
                echo "skip:needs cargo-zigbuild (cargo install cargo-zigbuild --locked) and zig (https://ziglang.org/download)"
            elif ! has zig; then
                echo "skip:needs zig on the PATH (https://ziglang.org/download)"
            else
                echo "cargo zigbuild"
            fi
            ;;
        linux:x86_64-pc-windows-msvc)
            if ! has cargo-xwin; then
                echo "skip:needs cargo-xwin (cargo install cargo-xwin --locked) and LLVM's clang-cl, or build it on Windows"
            elif ! has clang-cl && ! has clang; then
                echo "skip:needs LLVM's clang (clang-cl) for cargo-xwin, or build it on Windows"
            else
                echo "cargo xwin build"
            fi
            ;;
        windows:x86_64-pc-windows-msvc) echo "cargo build" ;;
        *:*-apple-darwin) echo "skip:build it on a Mac" ;;
        *:*-unknown-linux-musl) echo "skip:build it on Linux" ;;
        *:*-windows-msvc) echo "skip:build it on Linux with cargo-xwin, or on Windows" ;;
        *) echo "skip:not a release target (${ALL[*]})" ;;
    esac
}

# Whether this machine runs a program built for $1.
runs_here() {
    case "$host:$arch:$1" in
        linux:x86_64:x86_64-unknown-linux-musl | linux:aarch64:aarch64-unknown-linux-musl) return 0 ;;
        macos:aarch64:aarch64-apple-darwin | macos:*:x86_64-apple-darwin) return 0 ;;
        windows:*:x86_64-pc-windows-msvc) return 0 ;;
        *) return 1 ;;
    esac
}

sha256() {
    if has sha256sum; then
        sha256sum "$1"
    else
        shasum -a 256 "$1"
    fi
}

# Zip the folder $2 (in $1) into the file $3.
zip_folder() {
    if has zip; then
        (cd "$1" && zip -qr "$3" "$2")
    elif has python3; then
        (cd "$1" && python3 -I -m zipfile -c "$3" "$2")
    elif has powershell.exe; then
        (cd "$1" && powershell.exe -NoProfile -Command "Compress-Archive -Path '$2' -DestinationPath '$3'")
    else
        echo "needs zip, python3 or powershell to make a zip" >&2
        return 1
    fi
}

mkdir -p dist
dist="$(pwd)/dist"
stage="$(pwd)/target/release-stage"
results=()
failed=0

for target in "${targets[@]}"; do
    how="$(builder "$target")"
    if [[ "$how" == skip:* ]]; then
        results+=("$target  skipped: ${how#skip:}")
        [[ "$named" == 1 ]] && failed=1
        continue
    fi
    echo "== $target: $how"
    if has rustup && ! rustup target list --installed | grep -qx "$target"; then
        rustup target add "$target"
    fi
    # shellcheck disable=SC2086 # $how is the cargo command, in words.
    if ! CARGO_PROFILE_RELEASE_STRIP=true $how --release --locked -p ter-cli --target "$target"; then
        results+=("$target  FAILED: the build failed")
        failed=1
        continue
    fi

    exe=ter
    [[ "$target" == *windows* ]] && exe=ter.exe
    built="target/$target/release/$exe"
    if [[ "$target" == *linux-musl ]]; then
        if readelf -l "$built" 2>/dev/null | grep -q INTERP || readelf -d "$built" 2>/dev/null | grep -q NEEDED; then
            results+=("$target  FAILED: the binary is not static")
            failed=1
            continue
        fi
    fi
    if runs_here "$target"; then
        said="$("$built" --version 2>&1 || true)"
        if [[ "$said" != "ter $version" ]]; then
            results+=("$target  FAILED: the binary says '$said', not 'ter $version'")
            failed=1
            continue
        fi
    fi

    name="ter-$version-$target"
    rm -rf "${stage:?}/$name"
    mkdir -p "$stage/$name"
    cp "$built" README.md LICENSE-MIT LICENSE-APACHE "$stage/$name/"
    if [[ "$target" == *windows* ]]; then
        archive="$name.zip"
        rm -f "$dist/$archive"
        zip_folder "$stage" "$name" "$dist/$archive"
    else
        archive="$name.tar.gz"
        owner=()
        tar --version 2>/dev/null | grep -q 'GNU tar' && owner=(--owner=0 --group=0 --numeric-owner)
        # COPYFILE_DISABLE: no ._ files from a Mac's extended attributes.
        COPYFILE_DISABLE=1 tar -czf "$dist/$archive" ${owner[@]+"${owner[@]}"} -C "$stage" "$name"
    fi
    (cd "$dist" && sha256 "$archive" >"$archive.sha256")
    results+=("$target  built: dist/$archive ($(du -h "$dist/$archive" | cut -f 1)), dist/$archive.sha256")
done

echo
echo "ter $version on $host ($arch):"
printf '  %s\n' "${results[@]}"
exit "$failed"
