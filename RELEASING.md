# Releasing ter

ter is installed three ways, and a release serves all of them: from
crates.io (`cargo install`), and from the archives on the GitHub release
(`install.sh`, `install.ps1`, `cargo binstall`, and `ter self-update` of
a ter installed by those). `ter self-update` learns the newest version
from crates.io, then downloads that version's archive from the GitHub
release tagged `v<version>`. So the archives go up right after the crates
are published: until they do, a ter from an archive says the release
files are not there yet and changes nothing.

## Per release

1. Release the crates as usual: the version, `scripts/check.sh`, the
   commit and the tag `v<version>`.
2. Publish the crates to crates.io and push the tag.
3. Build the archives (they land in `dist/`, which git ignores):

   | Machine | Command | Builds |
   |---|---|---|
   | Mac (Apple silicon or Intel) | `scripts/build-release.sh <version>` | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
   | Linux x86_64 | `scripts/build-release.sh <version>` | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, and `x86_64-pc-windows-msvc` when cargo-xwin and LLVM are there |
   | Windows (only if Linux did not build it) | `scripts/build-release.sh <version> x86_64-pc-windows-msvc` in Git Bash | `x86_64-pc-windows-msvc` |

   Each run ends with a list: built, skipped (and what it needs) or
   failed. The Apple targets need a Mac: serialport links Apple's IOKit.

   What the Linux machine needs once: `cargo install cargo-zigbuild
   --locked` and [zig](https://ziglang.org/download) on the PATH (the
   TLS library has C code, and zig compiles it for musl on both
   architectures). For Windows: `cargo install cargo-xwin --locked` and
   LLVM (`clang-cl`); cargo-xwin downloads Microsoft's CRT and Windows SDK
   on its first run, which means accepting Microsoft's license for them.
   The script adds the Rust targets itself when rustup is there.

4. On the GitHub release of tag `v<version>`, upload from `dist/` the
   five archives and their five `.sha256` files:

   ```
   ter-<version>-x86_64-unknown-linux-musl.tar.gz      (+ .sha256)
   ter-<version>-aarch64-unknown-linux-musl.tar.gz     (+ .sha256)
   ter-<version>-aarch64-apple-darwin.tar.gz           (+ .sha256)
   ter-<version>-x86_64-apple-darwin.tar.gz            (+ .sha256)
   ter-<version>-x86_64-pc-windows-msvc.zip            (+ .sha256)
   ```

   Mark it the latest release: the installers ask GitHub for
   `releases/latest`.

5. Check: on a machine with no Rust, run
   `curl -fsSL https://raw.githubusercontent.com/theembeddedrustacean/ter-cli/main/install.sh | sh`,
   then `ter --version`.

`install.sh` and `install.ps1` are not uploaded: the one-line installers
take them from the repo's `main` branch on raw.githubusercontent.com, so a
change to them is live once it is on `main`.

## Names that must not change

`install.sh`, `install.ps1`, `ter self-update` and the
`[package.metadata.binstall]` table in `ter-cli/Cargo.toml` all expect:

- the tag `v<version>`;
- the archive `ter-<version>-<target>.tar.gz` (`.zip` for Windows), holding
  the folder `ter-<version>-<target>` with `ter` (`ter.exe`) in it;
- next to it `<archive>.sha256`, in `sha256sum`'s format.

A ter installed by the installers has `.ter-install.json` next to it;
that is how `ter self-update` knows to update it from the release
archives rather than with cargo.
