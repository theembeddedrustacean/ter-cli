//! ter as a prebuilt program: the release archives on GitHub that the
//! one-line installers and `cargo binstall` download, the note the
//! installers leave next to ter, and putting a newer ter in the place of
//! the one that runs.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// Where the release archives are. `TER_RELEASES_URL` names another place
/// (the tests' own).
const RELEASES: &str = "https://github.com/theembeddedrustacean/ter-cli/releases";

/// The note `install.sh` and `install.ps1` write next to the ter they
/// install. A ter with this file beside it was installed from a release
/// archive and updates itself from one.
pub const MARKER: &str = ".ter-install.json";

/// The one-line installers, as the README gives them.
pub const INSTALL_SH: &str = "curl -fsSL https://raw.githubusercontent.com/theembeddedrustacean/ter-cli/main/install.sh | sh";
pub const INSTALL_PS1: &str = "powershell -ExecutionPolicy Bypass -c \"irm https://raw.githubusercontent.com/theembeddedrustacean/ter-cli/main/install.ps1 | iex\"";

/// The installer for this machine.
pub fn install_command() -> &'static str {
    if cfg!(windows) {
        INSTALL_PS1
    } else {
        INSTALL_SH
    }
}

/// The release target built for an operating system and architecture, as
/// `std::env::consts` names them. Linux gets the static (musl) build,
/// which runs on any distribution.
pub fn target(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        _ => return None,
    })
}

/// The release target of this machine.
pub fn this_target() -> Option<&'static str> {
    target(std::env::consts::OS, std::env::consts::ARCH)
}

/// The archive of `version` for `target`: a zip for Windows, else a
/// gzipped tar. Either holds the folder `ter-<version>-<target>`.
pub fn asset(version: &str, target: &str) -> String {
    let ext = if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("ter-{version}-{target}.{ext}")
}

/// Where the archive's ter is, inside the archive.
pub fn program_in_archive(version: &str, target: &str) -> String {
    let exe = if target.contains("windows") {
        ".exe"
    } else {
        ""
    };
    format!("ter-{version}-{target}/ter{exe}")
}

/// The address of a file of release `version`.
pub fn url(version: &str, file: &str) -> String {
    let base = std::env::var("TER_RELEASES_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| RELEASES.into());
    url_in(&base, version, file)
}

fn url_in(base: &str, version: &str, file: &str) -> String {
    format!("{}/download/v{version}/{file}", base.trim_end_matches('/'))
}

/// The SHA-256 of `bytes`, in lower case hex.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether `bytes` are the file `name` that the checksum file `sums`
/// describes. `sums` is what `sha256sum` and `shasum -a 256` print: the
/// hash, then the file name (an `*` before it is allowed). A file name
/// that is not `name` is refused, so one archive's checksum never passes
/// for another.
pub fn check_sha256(bytes: &[u8], sums: &str, name: &str) -> Result<(), String> {
    let mut words = sums.split_whitespace();
    let want = words
        .next()
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| format!("the checksum file of {name} holds no SHA-256"))?
        .to_ascii_lowercase();
    if let Some(file) = words.next().map(|f| f.trim_start_matches('*'))
        && file != name
    {
        return Err(format!("the checksum file of {name} is for {file}"));
    }
    let got = sha256(bytes);
    if got != want {
        return Err(format!(
            "{name} is not the file the release lists (SHA-256 {got}, the release says {want})"
        ));
    }
    Ok(())
}

/// The body of `url`, or why it could not be had.
pub async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let http = reqwest::Client::builder()
        .user_agent(concat!(
            "ter-cli/",
            env!("CARGO_PKG_VERSION"),
            " (",
            env!("CARGO_PKG_REPOSITORY"),
            ")"
        ))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let bytes = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    Ok(bytes.to_vec())
}

/// Unpack `archive` into the folder `into` with the system's `tar`, which
/// reads gzipped tars everywhere and, on Windows (10 and newer), zips.
pub fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let tar = if cfg!(windows) {
        std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .unwrap_or_else(|| PathBuf::from("tar"))
    } else {
        PathBuf::from("tar")
    };
    let flags = if cfg!(windows) { "-xf" } else { "-xzf" };
    let out = Command::new(&tar)
        .arg(flags)
        .arg(archive)
        .arg("-C")
        .arg(into)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run {}: {e}", tar.display()))?;
    if !out.status.success() {
        return Err(format!(
            "tar could not unpack {}: {}",
            archive.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Put the program `new` where `exe` is. On Unix the rename replaces the
/// file while the old ter goes on running from the one it opened. Windows
/// cannot replace a program that runs, but can rename it: the old ter
/// moves aside to `ter.old.exe` (removed by the next update), and is moved
/// back if the new one cannot take its place.
pub fn replace(exe: &Path, new: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755))?;
    }
    if cfg!(windows) {
        let aside = aside(exe);
        std::fs::remove_file(&aside).ok();
        std::fs::rename(exe, &aside)?;
        if let Err(e) = std::fs::rename(new, exe) {
            std::fs::rename(&aside, exe).ok();
            return Err(e);
        }
        Ok(())
    } else {
        std::fs::rename(new, exe)
    }
}

/// Where Windows' old ter waits to be removed.
pub fn aside(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("ter.old{}", std::env::consts::EXE_SUFFIX))
}

/// The note next to an installed ter, with its version and target.
pub fn marker(version: &str, target: &str, by: &str) -> String {
    serde_json::json!({"installed_by": by, "version": version, "target": target}).to_string() + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_machine_gets_its_own_archive() {
        let cases = [
            (
                "linux",
                "x86_64",
                "ter-0.1.15-x86_64-unknown-linux-musl.tar.gz",
            ),
            (
                "linux",
                "aarch64",
                "ter-0.1.15-aarch64-unknown-linux-musl.tar.gz",
            ),
            ("macos", "x86_64", "ter-0.1.15-x86_64-apple-darwin.tar.gz"),
            ("macos", "aarch64", "ter-0.1.15-aarch64-apple-darwin.tar.gz"),
            ("windows", "x86_64", "ter-0.1.15-x86_64-pc-windows-msvc.zip"),
        ];
        for (os, arch, want) in cases {
            let target = target(os, arch).unwrap();
            assert_eq!(asset("0.1.15", target), want, "{os} {arch}");
        }
        assert_eq!(
            program_in_archive("0.1.15", "x86_64-pc-windows-msvc"),
            "ter-0.1.15-x86_64-pc-windows-msvc/ter.exe"
        );
        assert_eq!(
            program_in_archive("0.1.15", "aarch64-apple-darwin"),
            "ter-0.1.15-aarch64-apple-darwin/ter"
        );
    }

    #[test]
    fn a_machine_with_no_release_build_gets_none() {
        assert_eq!(target("windows", "aarch64"), None);
        assert_eq!(target("freebsd", "x86_64"), None);
        assert_eq!(target("linux", "riscv64"), None);
    }

    #[test]
    fn a_release_file_is_under_its_version_tag() {
        assert_eq!(
            url_in(RELEASES, "0.1.15", "a.zip"),
            "https://github.com/theembeddedrustacean/ter-cli/releases/download/v0.1.15/a.zip"
        );
        assert_eq!(
            url_in("http://127.0.0.1:8000/", "1.0.0", "b"),
            "http://127.0.0.1:8000/download/v1.0.0/b"
        );
    }

    const NAME: &str = "ter-0.1.15-x86_64-unknown-linux-musl.tar.gz";

    #[test]
    fn the_archive_the_checksum_names_passes() {
        let bytes = b"the archive";
        let sum = sha256(bytes);
        assert_eq!(
            check_sha256(bytes, &format!("{sum}  {NAME}\n"), NAME),
            Ok(())
        );
        // shasum's binary mark, upper case hex, the hash alone.
        assert_eq!(check_sha256(bytes, &format!("{sum} *{NAME}"), NAME), Ok(()));
        assert_eq!(check_sha256(bytes, &sum.to_ascii_uppercase(), NAME), Ok(()));
    }

    #[test]
    fn a_changed_archive_or_a_wrong_checksum_file_is_refused() {
        let sum = sha256(b"the archive");
        let err =
            check_sha256(b"the archive, changed", &format!("{sum}  {NAME}"), NAME).unwrap_err();
        assert!(err.contains("is not the file the release lists"), "{err}");
        let err = check_sha256(b"the archive", &format!("{sum}  other.tar.gz"), NAME).unwrap_err();
        assert!(err.contains("is for other.tar.gz"), "{err}");
        for sums in ["", "Not Found", "abc123  x"] {
            let err = check_sha256(b"the archive", sums, NAME).unwrap_err();
            assert!(err.contains("holds no SHA-256"), "{sums}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_unpacks_and_its_ter_replaces_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("src/ter-9.0.0-x");
        std::fs::create_dir_all(&top).unwrap();
        std::fs::write(top.join("ter"), "new").unwrap();
        let archive = dir.path().join("a.tar.gz");
        let made = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.path().join("src"))
            .arg("ter-9.0.0-x")
            .status()
            .unwrap();
        assert!(made.success());
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        unpack(&archive, &out).unwrap();
        let new = out.join("ter-9.0.0-x/ter");
        let exe = dir.path().join("ter");
        std::fs::write(&exe, "old").unwrap();
        replace(&exe, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
        assert!(!new.exists());

        let err = unpack(&dir.path().join("missing.tar.gz"), &out).unwrap_err();
        assert!(err.contains("could not unpack"), "{err}");
    }
}
