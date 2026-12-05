//! A Python of ter's own, for sim86, on a machine whose Python cannot
//! make one: none on the PATH, one older than sim86 takes, or one without
//! `venv` (Debian and Ubuntu ship it as a package of its own).
//!
//! It is a standalone CPython build from python-build-standalone, the
//! builds uv and Rye install: one archive per platform, which unpacks to a
//! folder that runs where it is, with no installer, no admin rights and
//! nothing outside ter's tools folder. ter pins one release and the SHA-256
//! of each archive, so what it unpacks is exactly what was checked here;
//! an archive that does not match is refused and nothing is installed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::output::CliError;

/// The python-build-standalone release and the CPython in it.
pub const RELEASE: &str = "20261201";
pub const VERSION: &str = "3.12.16";

/// Where the archives are. `TER_PYTHON_URL` names another folder (the
/// tests' own); the SHA-256 pins hold for it too.
const BASE: &str =
    "https://github.com/astral-sh/python-build-standalone/releases/download/20261201";
pub const URL_ENV: &str = "TER_PYTHON_URL";

/// One platform's archive.
#[derive(Debug, PartialEq, Eq)]
pub struct Build {
    pub triple: &'static str,
    pub sha256: &'static str,
}

/// `(std::env::consts::OS, ARCH, build)`.
const BUILDS: [(&str, &str, Build); 6] = [
    (
        "linux",
        "x86_64",
        Build {
            triple: "x86_64-unknown-linux-gnu",
            sha256: "9c494efad4224aa6f6ed2e0083ff26abd2a743c6698451fd99758974b453a617",
        },
    ),
    (
        "linux",
        "aarch64",
        Build {
            triple: "aarch64-unknown-linux-gnu",
            sha256: "75e8448caee1ad84d8ed3b923e7f48046da746b5f944acc9ff0834b5d27d4f67",
        },
    ),
    (
        "macos",
        "x86_64",
        Build {
            triple: "x86_64-apple-darwin",
            sha256: "67787e702e1deee0e5b718668371b122ae3df669298890c47a5a1b03874b1607",
        },
    ),
    (
        "macos",
        "aarch64",
        Build {
            triple: "aarch64-apple-darwin",
            sha256: "36a3944fac60849b70a557f7b3ae6bbe71ffd8776a903b836e9517067de83f65",
        },
    ),
    (
        "windows",
        "x86_64",
        Build {
            triple: "x86_64-pc-windows-msvc",
            sha256: "952f83b16f7e8023bac5e1c48dba9e4c1b9a14d63341eb5433c05869093acb97",
        },
    ),
    (
        "windows",
        "aarch64",
        Build {
            triple: "aarch64-pc-windows-msvc",
            sha256: "78595db52b1583c4be3491581ec4116a0973e3ec22a8f216b6675fbac544fdfd",
        },
    ),
];

/// The archive for a platform, `None` where there is none.
pub fn select(os: &str, arch: &str) -> Option<&'static Build> {
    BUILDS
        .iter()
        .find(|(o, a, _)| *o == os && *a == arch)
        .map(|(_, _, b)| b)
}

impl Build {
    pub fn file(&self) -> String {
        format!(
            "cpython-{VERSION}+{RELEASE}-{}-install_only_stripped.tar.gz",
            self.triple
        )
    }
}

/// Whether `bytes` are the archive that was pinned.
pub fn check(bytes: &[u8], sha256: &str) -> Result<(), String> {
    let got: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got == sha256 {
        Ok(())
    } else {
        Err(format!("its SHA-256 is {got}, and ter expects {sha256}"))
    }
}

/// The folder ter unpacks its Python into, beside the sim86 folder.
pub fn home(sim86_home: &Path) -> PathBuf {
    sim86_home.parent().unwrap_or(sim86_home).join("python")
}

/// The interpreter in an unpacked archive's folder.
pub fn interpreter(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("python").join("python.exe")
    } else {
        home.join("python").join("bin").join("python3")
    }
}

/// ter's own Python: the one already unpacked, or downloaded, checked and
/// unpacked now.
pub async fn ensure(home: &Path) -> Result<PathBuf, CliError> {
    let fail = |m: String| CliError::new("install_failed", m);
    let python = interpreter(home);
    if python.is_file() {
        return Ok(python);
    }
    use std::env::consts::{ARCH, OS};
    let build = select(OS, ARCH).ok_or_else(|| {
        fail(format!(
            "sim86 needs Python, and there is no standalone Python for {OS} on {ARCH}: install Python 3.9 or newer with venv, then run `ter install sim86`."
        ))
    })?;
    let base = std::env::var(URL_ENV)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| BASE.to_string());
    let url = format!("{base}/{}", build.file());
    let bytes = reqwest::Client::builder()
        .user_agent(concat!("ter/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| fail(format!("Could not download {url}: {e}")))?
        .get(&url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| fail(format!("Could not download {url}: {e}")))?
        .bytes()
        .await
        .map_err(|e| fail(format!("Could not download {url}: {e}")))?;
    check(&bytes, build.sha256).map_err(|why| {
        fail(format!(
            "Refused the Python from {url}: {why}. Nothing was installed."
        ))
    })?;
    unpack(&bytes, home).map_err(|e| {
        fail(format!(
            "Could not unpack Python into {}: {e}",
            home.display()
        ))
    })?;
    if !python.is_file() {
        return Err(fail(format!(
            "The Python archive from {url} has no {}.",
            python.display()
        )));
    }
    Ok(python)
}

/// Unpack a `.tar.gz` into `home` with the system's tar (every Linux and
/// macOS, and Windows 10 on), whole or not at all.
fn unpack(bytes: &[u8], home: &Path) -> std::io::Result<()> {
    let parent = home.parent().unwrap_or(home);
    std::fs::create_dir_all(parent)?;
    let work = tempfile::Builder::new()
        .prefix(".python-")
        .tempdir_in(parent)?;
    let archive = work.path().join("python.tar.gz");
    std::fs::write(&archive, bytes)?;
    let into = work.path().join("python-home");
    std::fs::create_dir_all(&into)?;
    let tar = if cfg!(windows) {
        std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .filter(|t| t.is_file())
            .unwrap_or_else(|| PathBuf::from("tar"))
    } else {
        PathBuf::from("tar")
    };
    let status = Command::new(tar)
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&into)
        .stdin(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!("tar failed ({status})")));
    }
    if home.exists() {
        std::fs::remove_dir_all(home)?;
    }
    std::fs::rename(&into, home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_platform_ter_ships_for_has_its_archive() {
        let triple = |os, arch| select(os, arch).map(|b| b.triple);
        assert_eq!(triple("linux", "x86_64"), Some("x86_64-unknown-linux-gnu"));
        assert_eq!(
            triple("linux", "aarch64"),
            Some("aarch64-unknown-linux-gnu")
        );
        assert_eq!(triple("macos", "x86_64"), Some("x86_64-apple-darwin"));
        assert_eq!(triple("macos", "aarch64"), Some("aarch64-apple-darwin"));
        assert_eq!(triple("windows", "x86_64"), Some("x86_64-pc-windows-msvc"));
        assert_eq!(
            triple("windows", "aarch64"),
            Some("aarch64-pc-windows-msvc")
        );
        assert_eq!(select("linux", "riscv64"), None);
        assert_eq!(select("freebsd", "x86_64"), None);
        assert_eq!(
            select("linux", "x86_64").unwrap().file(),
            "cpython-3.12.16+20261201-x86_64-unknown-linux-gnu-install_only_stripped.tar.gz"
        );
    }

    #[test]
    fn every_pin_is_a_sha256_and_no_two_are_the_same() {
        let pins: Vec<_> = BUILDS.iter().map(|(_, _, b)| b.sha256).collect();
        for pin in &pins {
            assert_eq!(pin.len(), 64, "{pin}");
            assert!(
                pin.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
                "{pin}"
            );
        }
        let mut unique = pins.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), pins.len());
    }

    #[test]
    fn only_the_pinned_bytes_pass() {
        // SHA-256 of "abc".
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(check(b"abc", abc), Ok(()));
        let refused = check(b"abd", abc).unwrap_err();
        assert!(refused.contains(&format!("ter expects {abc}")), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_is_unpacked_whole_or_not_at_all() {
        let made = tempfile::tempdir().unwrap();
        let bin = made.path().join("python/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("python3"), "#!/bin/sh\n").unwrap();
        let archive = made.path().join("a.tar.gz");
        let tar = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(made.path())
            .arg("python")
            .status()
            .unwrap();
        assert!(tar.success());
        let bytes = std::fs::read(&archive).unwrap();

        let tools = tempfile::tempdir().unwrap();
        let home = tools.path().join("python");
        unpack(&bytes, &home).unwrap();
        assert!(interpreter(&home).is_file());

        // Not an archive: what was there stays, and nothing is left over.
        assert!(unpack(b"not an archive", &home).is_err());
        assert!(interpreter(&home).is_file());
        let left: Vec<_> = std::fs::read_dir(tools.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["python"]);
    }

    #[test]
    fn the_python_goes_beside_sim86() {
        let tools = Path::new("/data/ter/tools");
        assert_eq!(home(&tools.join("sim86")), tools.join("python"));
        let python = interpreter(&tools.join("python"));
        if cfg!(windows) {
            assert!(python.ends_with("python/python/python.exe"));
        } else {
            assert!(python.ends_with("python/python/bin/python3"));
        }
    }
}
