//! `ter install` against fake `cargo` and `rustup` on the PATH: what it
//! installs, and that a second run installs nothing.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

/// A machine with a fake cargo and rustup. `cargo install <crate>` writes
/// a program that prints its version (9.1.0, or what `newest-<crate>`
/// says) and records it for `cargo install --list`, unless that version
/// is there and there is no `--force`; `ter-cli` is a new ter in cargo's
/// bin folder, which logs what it is asked. rustup keeps its installed
/// targets, components and toolchains in files. Every call is logged.
/// crates.io's index lists the same newest ter-cli as cargo installs.
struct Machine {
    root: tempfile::TempDir,
    index: String,
}

const CARGO: &str = r#"#!/bin/sh
echo "cargo $*" >> "$FAKE/log"
[ "$1" = +stable ] && shift
if [ "$1" = --version ]; then
  echo "${FAKE_CARGO_VERSION:-cargo 1.91.0 (ea2d97820 2025-10-10)}"
  exit 0
fi
[ "$1" = install ] || exit 1
if [ "$2" = --list ]; then
  cat "$FAKE/installed" 2>/dev/null
  exit 0
fi
case "$2" in
  probe-rs-tools) bin=probe-rs ;;
  ter-cli) bin=ter ;;
  *) bin="$2" ;;
esac
v="$(cat "$FAKE/newest-$2" 2>/dev/null || echo 9.1.0)"
case " $* " in *" --force "*) force=1 ;; *) force= ;; esac
if [ -z "$force" ] && grep -qx "$2 v$v:" "$FAKE/installed" 2>/dev/null; then
  echo "     Ignored package \`$2 v$v\` is already installed" >&2
  exit 0
fi
grep -v "^$2 v" "$FAKE/installed" > "$FAKE/installed.new" 2>/dev/null
echo "$2 v$v:" >> "$FAKE/installed.new"
mv "$FAKE/installed.new" "$FAKE/installed"
if [ "$bin" = ter ]; then
  printf '#!/bin/sh\necho "new ter $*" >> "$FAKE/log"\n[ "$1" = --version ] && echo "ter %s"\n[ "$1" = --json ] && echo "{\\"updated\\": []}"\nexit 0\n' "$v" > "$CARGO_HOME/bin/ter.new"
  chmod +x "$CARGO_HOME/bin/ter.new"
  mv "$CARGO_HOME/bin/ter.new" "$CARGO_HOME/bin/ter"
else
  printf '#!/bin/sh\necho "%s %s"\n' "$bin" "$v" > "$FAKE/bin/$bin"
  chmod +x "$FAKE/bin/$bin"
fi
"#;

const RUSTUP: &str = r#"#!/bin/sh
echo "rustup $*" >> "$FAKE/log"
touch "$FAKE/targets" "$FAKE/components"
case "$1 $2" in
  "toolchain list") cat "$FAKE/toolchains" ;;
  "toolchain install") echo "$3-x86_64-unknown-linux-gnu" >> "$FAKE/toolchains" ;;
  "target list") cat "$FAKE/targets" ;;
  "target add") echo "$3" >> "$FAKE/targets" ;;
  "component list") cat "$FAKE/components" ;;
  "component add") echo "$3" >> "$FAKE/components" ;;
  *) exit 1 ;;
esac
"#;

impl Machine {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let fake = root.path().to_path_buf();
        let site = serve(move |_| {
            let newest = std::fs::read_to_string(fake.join("newest-ter-cli"))
                .unwrap_or_else(|_| "9.1.0".into());
            (200, index(newest.trim()).into_bytes())
        });
        let m = Self {
            root,
            index: format!("{site}/te/r-/ter-cli"),
        };
        std::fs::create_dir_all(m.bin()).unwrap();
        m.program("cargo", CARGO);
        m.program("rustup", RUSTUP);
        std::fs::write(
            m.root.path().join("toolchains"),
            "stable-x86_64-unknown-linux-gnu (default)\n",
        )
        .unwrap();
        m
    }

    fn bin(&self) -> PathBuf {
        self.root.path().join("bin")
    }

    fn program(&self, name: &str, script: &str) {
        let path = self.bin().join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root.path().join("log")).unwrap_or_default()
    }

    fn ter(&self, dir: &Path, args: &[&str]) -> Output {
        self.ter_with(dir, args, &[])
    }

    fn ter_with(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.run(
            Path::new(env!("CARGO_BIN_EXE_ter")),
            dir,
            &["install"],
            args,
            env,
        )
    }

    fn run(
        &self,
        ter: &Path,
        dir: &Path,
        command: &[&str],
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Output {
        let mut cmd = Command::new(ter);
        cmd.args(command)
            .args(args)
            .current_dir(dir)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin().display()))
            .env("FAKE", self.root.path())
            .env("HOME", self.root.path())
            .env("CARGO_HOME", self.root.path().join("cargo-home"))
            .env("TER_KEYCHAIN", "off")
            .env("TER_CONFIG_DIR", self.root.path().join("config"))
            .env("TER_TOOLS_DIR", self.tools())
            .env("TER_CRATES_INDEX", &self.index)
            .env_remove("SIM86_API_KEY")
            .envs(env.iter().copied());
        busy_retry(|| cmd.output())
    }

    /// cargo's bin folder, where `cargo install` puts what it installs.
    fn cargo_bin(&self) -> PathBuf {
        self.root.path().join("cargo-home").join("bin")
    }

    /// A tool cargo installed at `version`, as `cargo install` leaves it.
    fn cargo_installed(&self, krate: &str, program: &str, version: &str) {
        let list = self.root.path().join("installed");
        let mut had = std::fs::read_to_string(&list).unwrap_or_default();
        had.push_str(&format!("{krate} v{version}:\n    {program}\n"));
        std::fs::write(&list, had).unwrap();
        self.program(
            program,
            &format!("#!/bin/sh\necho \"{program} {version}\"\n"),
        );
    }

    /// A ter that cargo installed: this ter, copied into cargo's bin
    /// folder and recorded as cargo records it.
    fn cargo_ter(&self) -> PathBuf {
        std::fs::create_dir_all(self.cargo_bin()).unwrap();
        let ter = self.cargo_bin().join("ter");
        std::fs::copy(env!("CARGO_BIN_EXE_ter"), &ter).unwrap();
        std::fs::write(
            self.root.path().join("cargo-home/.crates2.json"),
            r#"{"installs": {"ter-cli 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)": {"bins": ["ter"]}}}"#,
        )
        .unwrap();
        ter
    }

    /// `ter self-update` of a ter that cargo installed.
    fn self_update(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let ter = self.cargo_ter();
        let dir = tempfile::tempdir().unwrap();
        self.run(&ter, dir.path(), &["self-update"], args, env)
    }

    /// A ter that `install.sh` installed: this ter, copied into ~/.ter/bin
    /// with the installer's note beside it.
    fn installer_ter(&self) -> PathBuf {
        let dir = self.root.path().join(".ter/bin");
        std::fs::create_dir_all(&dir).unwrap();
        let ter = dir.join("ter");
        std::fs::copy(env!("CARGO_BIN_EXE_ter"), &ter).unwrap();
        std::fs::write(
            dir.join(".ter-install.json"),
            r#"{"installed_by": "install.sh", "version": "0.1.0", "target": "x"}"#,
        )
        .unwrap();
        ter
    }

    /// A machine with no Rust: no cargo, no rustup.
    fn without_rust(&self) {
        std::fs::remove_file(self.bin().join("cargo")).unwrap();
        std::fs::remove_file(self.bin().join("rustup")).unwrap();
    }

    /// ter's releases on a web server, with release `version` for this
    /// machine: its archive holds a ter that logs what it is asked. With
    /// `tampered`, the archive served is not the one its checksum is of.
    fn releases(&self, version: &str, tampered: bool) -> String {
        let name = asset(version);
        let work = self.root.path().join("release");
        let top = work.join(format!("ter-{version}-{}", target()));
        std::fs::create_dir_all(&top).unwrap();
        let ter = top.join("ter");
        std::fs::write(
            &ter,
            format!(
                "#!/bin/sh\necho \"released ter $*\" >> \"$FAKE/log\"\n[ \"$1\" = --version ] && echo \"ter {version}\"\n[ \"$1\" = --json ] && echo '{{\"updated\": []}}'\nexit 0\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ter, std::fs::Permissions::from_mode(0o755)).unwrap();
        let archive = work.join(&name);
        let made = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&work)
            .arg(top.file_name().unwrap())
            .status()
            .unwrap();
        assert!(made.success());
        let mut bytes = std::fs::read(&archive).unwrap();
        let sums = format!("{}  {name}\n", sha256(&bytes));
        if tampered {
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
        }
        let path = format!("/download/v{version}/{name}");
        serve(move |asked| {
            if asked == path {
                (200, bytes.clone())
            } else if asked == format!("{path}.sha256") {
                (200, sums.clone().into_bytes())
            } else {
                (404, b"Not Found".to_vec())
            }
        })
    }

    /// `command` of a ter that cargo installed, at a terminal where the
    /// learner types `typed`: stdout is captured, `stderr` holds what the
    /// terminal showed.
    fn at_terminal(&self, command: &[&str], env: &[(&str, &str)], typed: &str) -> Output {
        let ter = self.cargo_ter();
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&ter);
        cmd.args(command)
            .current_dir(dir.path())
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin().display()))
            .env("FAKE", self.root.path())
            .env("HOME", self.root.path())
            .env("CARGO_HOME", self.root.path().join("cargo-home"))
            .env("TER_KEYCHAIN", "off")
            .env("TER_CONFIG_DIR", self.root.path().join("config"))
            .env("TER_TOOLS_DIR", self.tools())
            .env("TER_CRATES_INDEX", &self.index)
            .envs(env.iter().copied());
        terminal(cmd, typed)
    }

    /// ter's own tools folder on this machine.
    fn tools(&self) -> PathBuf {
        self.root.path().join("tools")
    }
}

/// `start` again while Linux says the program is busy: a test thread that
/// forked while another wrote a program keeps it open for writing until
/// its child runs.
fn busy_retry<T>(mut start: impl FnMut() -> std::io::Result<T>) -> T {
    for _ in 0..100 {
        match start() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result.unwrap(),
        }
    }
    start().unwrap()
}

/// A web server on this machine: every request gets the status and JSON
/// body `answer` gives for its path. Returns its address.
fn serve(answer: impl Fn(&str) -> (u16, Vec<u8>) + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).ok();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) <= 2 {
                    break;
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (status, body) = answer(&path);
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            )
            .ok();
            stream.write_all(&body).ok();
        }
    });
    url
}

/// ter-cli's file in crates.io's sparse index, `newest` the newest release:
/// a yanked and a prerelease version above it do not count.
fn index(newest: &str) -> String {
    [
        r#"{"name":"ter-cli","vers":"0.1.0","deps":[],"cksum":"x","features":{},"yanked":false}"#.to_string(),
        format!(r#"{{"name":"ter-cli","vers":"{newest}","deps":[],"cksum":"x","features":{{}},"yanked":false}}"#),
        r#"{"name":"ter-cli","vers":"99.0.0","deps":[],"cksum":"x","features":{},"yanked":true}"#.to_string(),
        r#"{"name":"ter-cli","vers":"98.0.0-rc.1","deps":[],"cksum":"x","features":{},"yanked":false}"#.to_string(),
    ]
    .join("\n")
}

/// Run `cmd` with its stdin and stderr on a new terminal, where `typed` is
/// typed. Its `stderr` is what the terminal showed, typing included.
fn terminal(mut cmd: Command, typed: &str) -> Output {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let slave = OwnedFd::from(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap(),
    );
    let mut master = std::fs::File::from(master);
    cmd.stdin(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .stdout(Stdio::piped());
    let child = busy_retry(|| cmd.spawn());
    // The command's own copies are the last: the terminal closes with it.
    drop(cmd);
    master.write_all(typed.as_bytes()).unwrap();
    let shown = std::thread::spawn(move || {
        let mut shown = Vec::new();
        let mut buf = [0; 4096];
        // Linux says EIO once every program on the terminal has left.
        while let Ok(n) = master.read(&mut buf) {
            if n == 0 {
                break;
            }
            shown.extend_from_slice(&buf[..n]);
        }
        shown
    });
    let mut out = child.wait_with_output().unwrap();
    out.stderr = shown.join().unwrap();
    out
}

/// Plays Python, the one on the PATH and, once `-m venv` has copied it,
/// the one of the environment: `--version`, `-c` (the check for venv,
/// which `$FAKE_PYTHON_NO_VENV` fails), `-m venv <dir>`, `-m pip
/// install ...` (after which the sim86 package is "there"), and ter's
/// helper, which it answers for. Every call is logged.
const PYTHON: &str = r#"#!/bin/sh
echo "python $*" >> "$FAKE/log"
case "$1" in
  --version) echo "Python ${FAKE_PYTHON_VERSION:-3.12.3}"; exit 0 ;;
  -c) [ -z "$FAKE_PYTHON_NO_VENV" ] ; exit ;;
  -m)
    case "$2" in
      venv) mkdir -p "$3/bin" && cp "$0" "$3/bin/python" ;;
      pip) echo "${FAKE_SIM86_NEWEST:-0.2.0}" > "$FAKE/sim86-package" ;;
    esac
    exit 0 ;;
esac
[ -f "$1" ] || { echo "python: can't open file '$1'" >&2; exit 2; }
if [ ! -f "$FAKE/sim86-package" ]; then
  echo '{"helper": 1, "ok": false, "python": "3.12.3", "error": {"kind": "missing", "message": "the sim86 package is not in this Python"}}'
  exit 0
fi
v="$(cat "$FAKE/sim86-package")"
case "$2" in
  version) echo "{\"helper\": 1, \"ok\": true, \"python\": \"3.12.3\", \"sim86\": \"$v\"}" ;;
  balance)
    if [ -n "$SIM86_API_KEY" ]; then
      echo "{\"helper\": 1, \"ok\": true, \"python\": \"3.12.3\", \"sim86\": \"$v\", \"balance\": {\"credits\": 87, \"plan\": \"free\"}}"
    else
      echo "{\"helper\": 1, \"ok\": false, \"sim86\": \"$v\", \"error\": {\"kind\": \"no_key\", \"message\": \"no API key: set SIM86_API_KEY, or run sim86 login\"}}"
    fi ;;
esac
"#;

fn project(config: &str, toolchain: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".cargo")).unwrap();
    std::fs::write(dir.path().join(".cargo/config.toml"), config).unwrap();
    if let Some(t) = toolchain {
        std::fs::write(dir.path().join("rust-toolchain.toml"), t).unwrap();
    }
    dir
}

fn c3() -> tempfile::TempDir {
    project(
        "[target.riscv32imc-unknown-none-elf]\nrunner = \"espflash flash --monitor --chip esp32c3\"\n\n[build]\ntarget = \"riscv32imc-unknown-none-elf\"\n",
        Some(
            "[toolchain]\nchannel = \"stable\"\ncomponents = [\"rust-src\"]\ntargets = [\"riscv32imc-unknown-none-elf\"]\n",
        ),
    )
}

fn text(o: &[u8]) -> String {
    String::from_utf8_lossy(o).into_owned()
}

fn installs(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| {
            l.starts_with("cargo install") || l.contains(" add ") || l.contains(" install ")
        })
        .collect()
}

#[test]
fn tools_and_targets_are_installed_once_and_the_second_run_is_a_no_op() {
    let m = Machine::new();
    let dir = c3();
    let first = m.ter(dir.path(), &["targets", "espflash", "probe-rs"]);
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert_eq!(
        installs(&m.log()),
        [
            "rustup component add rust-src --toolchain stable",
            "rustup target add riscv32imc-unknown-none-elf --toolchain stable",
            "cargo install espflash --locked",
            "cargo install probe-rs-tools --locked",
        ]
    );
    let out = text(&first.stdout);
    assert!(out.contains("Installed espflash."), "{out}");
    assert!(
        out.contains("Rust toolchain stable is already installed"),
        "{out}"
    );

    let before = m.log();
    let second = m.ter(dir.path(), &["targets", "espflash", "probe-rs"]);
    assert!(second.status.success(), "{}", text(&second.stderr));
    assert_eq!(
        installs(&m.log()).len(),
        installs(&before).len(),
        "{}",
        m.log()
    );
    let out = text(&second.stdout);
    assert!(
        out.contains("espflash is already installed (9.1.0"),
        "{out}"
    );
    assert!(
        out.contains("Rust target riscv32imc-unknown-none-elf (stable) is already installed"),
        "{out}"
    );
    assert!(!out.contains("Installing"), "{out}");
}

#[test]
fn json_answers_one_document_with_what_was_done() {
    let m = Machine::new();
    let dir = c3();
    let out = m.ter(dir.path(), &["espflash", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["tools"][0]["tool"], "espflash");
    assert_eq!(v["tools"][0]["items"][0]["state"], "installed");
    assert_eq!(
        v["tools"][0]["items"][0]["detail"],
        "cargo install espflash --locked"
    );

    let again = m.ter(dir.path(), &["espflash", "--json"]);
    let v: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(v["tools"][0]["items"][0]["state"], "present");
}

#[test]
fn a_folder_with_no_target_is_refused_before_anything_is_installed() {
    let m = Machine::new();
    let empty = tempfile::tempdir().unwrap();
    let out = m.ter(empty.path(), &["espflash", "targets"]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("error[no_project]"), "{err}");
    assert!(m.log().is_empty(), "{}", m.log());
}

#[test]
fn dir_names_the_project_to_read() {
    let m = Machine::new();
    let dir = project("[build]\ntarget = \"thumbv7em-none-eabihf\"\n", None);
    let elsewhere = tempfile::tempdir().unwrap();
    let out = m.ter(
        elsewhere.path(),
        &["targets", "--dir", dir.path().to_str().unwrap()],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        installs(&m.log()),
        ["rustup target add thumbv7em-none-eabihf"]
    );
}

#[test]
fn a_failing_install_stops_with_install_failed() {
    let m = Machine::new();
    m.program(
        "cargo",
        "#!/bin/sh\necho \"cargo $*\" >> \"$FAKE/log\"\nexit 101\n",
    );
    let dir = c3();
    let out = m.ter(dir.path(), &["espflash", "probe-rs"]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(
        err.contains("error[install_failed]: `cargo install espflash --locked` failed"),
        "{err}"
    );
    assert!(!m.log().contains("probe-rs-tools"), "{}", m.log());
}

#[test]
fn unreleased_tools_are_refused() {
    let m = Machine::new();
    let dir = c3();
    let out = m.ter(dir.path(), &["telemetry-firmware"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("error[not_available]"),
        "{}",
        text(&out.stderr)
    );
    assert!(m.log().is_empty());
}

#[test]
fn sim86_goes_into_ters_own_python_environment_with_the_helper_beside_it() {
    let m = Machine::new();
    m.program("python3", PYTHON);
    let dir = tempfile::tempdir().unwrap();
    let home = m.tools().join("sim86");

    let first = m.ter(dir.path(), &["sim86"]);
    assert!(first.status.success(), "{}", text(&first.stderr));
    let venv = home.join("venv");
    assert_eq!(
        m.log()
            .lines()
            .filter(|l| l.contains(" -m "))
            .collect::<Vec<_>>(),
        [
            format!("python -m venv {}", venv.display()),
            "python -m pip install --upgrade --quiet sim86>=0.2.0,<0.3".to_string(),
        ]
    );
    assert_eq!(
        std::fs::read_to_string(home.join("ter_sim86.py")).unwrap(),
        ter_telemetry::sim86::HELPER
    );
    let out = text(&first.stdout);
    assert!(
        out.contains(&format!("Installed sim86 0.2.0 in {}.", home.display())),
        "{out}"
    );
    // No key yet, and nobody to sign in: the install is done, and the
    // learner is told how ter signs them in.
    assert!(
        out.contains(&format!(
            "Run ter at a terminal and it starts `{} login` for you, or set SIM86_API_KEY.",
            venv.join("bin/sim86").display()
        )),
        "{out}"
    );

    // Again, with a key: nothing is installed, and the account is shown.
    let before = m.log();
    let key = "sk-sim86-never-shown";
    let again = m.ter_with(dir.path(), &["sim86", "--json"], &[("SIM86_API_KEY", key)]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert!(!m.log()[before.len()..].contains(" -m "), "{}", m.log());
    let v: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(
        v["tools"][0],
        serde_json::json!({
            "tool": "sim86",
            "path": home,
            "installed": false,
            "version": "0.2.0",
            "python": "3.12.3",
            "key": "accepted",
            "plan": "free",
            "credits": 87,
        })
    );
    assert!(!text(&again.stdout).contains(key) && !text(&again.stderr).contains(key));
    let said = m.ter_with(dir.path(), &["sim86"], &[("SIM86_API_KEY", key)]);
    assert!(
        text(&said.stdout).contains(
            "Your sim86 key is accepted: plan free, 87 credits (one a simulated minute). `ter run --sim sim86` is ready."
        ),
        "{}",
        text(&said.stdout)
    );

    // A helper someone changed is put back.
    std::fs::write(home.join("ter_sim86.py"), "print('edited')\n").unwrap();
    assert!(m.ter(dir.path(), &["sim86"]).status.success());
    assert_eq!(
        std::fs::read_to_string(home.join("ter_sim86.py")).unwrap(),
        ter_telemetry::sim86::HELPER
    );
    // A package older than ter takes is upgraded, and the learner is told.
    std::fs::write(m.root.path().join("sim86-package"), "0.1.4\n").unwrap();
    let before = m.log();
    let upgraded = m.ter(dir.path(), &["sim86"]);
    assert!(upgraded.status.success(), "{}", text(&upgraded.stderr));
    assert_eq!(
        m.log()[before.len()..]
            .lines()
            .filter(|l| l.contains(" -m "))
            .collect::<Vec<_>>(),
        ["python -m pip install --upgrade --quiet sim86>=0.2.0,<0.3"]
    );
    let out = text(&upgraded.stdout);
    assert!(
        out.contains(&format!(
            "Upgrading sim86 0.1.4 in {}: ter needs 0.2.0 or newer.",
            home.display()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("Installed sim86 0.2.0 in {}.", home.display())),
        "{out}"
    );
}

#[test]
fn sim86_without_a_python_that_fits_gets_ters_own_and_only_the_pinned_one() {
    // A server with an archive that is not the one ter pins.
    let archive = serve(|_| (200, "not the pinned archive".into()));
    let cases = [
        (
            ("FAKE_PYTHON_VERSION", "3.8.19"),
            "the Python here is Python 3.8.19, older than the 3.9 sim86 needs",
        ),
        (
            ("FAKE_PYTHON_NO_VENV", "1"),
            "the Python 3.12.3 here has no venv module",
        ),
    ];
    for (fake, why) in cases {
        let m = Machine::new();
        m.program("python3", PYTHON);
        m.program("python", PYTHON);
        let dir = tempfile::tempdir().unwrap();
        let out = m.ter_with(
            dir.path(),
            &["sim86"],
            &[fake, ("TER_PYTHON_URL", archive.as_str())],
        );
        assert!(!out.status.success());
        let said = text(&out.stdout);
        assert!(
            said.contains(&format!("sim86 is a Python package, and {why}")),
            "{said}"
        );
        assert!(
            said.contains(&format!(
                "ter is downloading a Python of its own (CPython 3.12.16, about 20 MB) into {}. The system's Python is left alone.",
                m.tools().join("python").display()
            )),
            "{said}"
        );
        let err = text(&out.stderr);
        assert!(err.contains("error[install_failed]"), "{err}");
        assert!(err.contains("Refused the Python from"), "{err}");
        assert!(err.contains("Nothing was installed."), "{err}");
        assert!(!m.tools().join("python").exists());
        assert!(!m.tools().join("sim86/venv").exists());
        assert!(!m.log().contains(" -m venv"), "{}", m.log());
    }
}

/// Plays rustup-init: logs its arguments and leaves the fake cargo and
/// rustup in cargo's bin folder, as rustup leaves the real ones.
const RUSTUP_INIT: &str = r#"#!/bin/sh
echo "rustup-init $*" >> "$FAKE/log"
mkdir -p "$CARGO_HOME/bin"
cp "$FAKE/kept/cargo" "$FAKE/kept/rustup" "$CARGO_HOME/bin/"
"#;

/// A machine with no Rust at all, and rustup's site, which serves
/// rustup-init with its SHA-256. Returns the site's address.
fn no_rust(m: &Machine) -> String {
    let kept = m.root.path().join("kept");
    std::fs::create_dir_all(&kept).unwrap();
    for program in ["cargo", "rustup"] {
        std::fs::rename(m.bin().join(program), kept.join(program)).unwrap();
    }
    use sha2::Digest;
    let sha: String = sha2::Sha256::digest(RUSTUP_INIT)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    serve(move |path| {
        if path.ends_with("/rustup-init.sha256") {
            (200, format!("{sha}  rustup-init").as_str().into())
        } else if path.ends_with("/rustup-init") {
            (200, RUSTUP_INIT.into())
        } else {
            (404, "{}".into())
        }
    })
}

#[test]
fn rustup_is_asked_for_and_enter_y_or_yes_installs_it() {
    let init = "rustup-init -y --default-toolchain stable --profile minimal";
    let question = "rustup is not on this machine. Install it now? [Y/n]";
    // Enter and y say yes, and the install goes on with what it can now do.
    for typed in ["\n", "y\n", "yes\n"] {
        let m = Machine::new();
        let site = no_rust(&m);
        let out = m.at_terminal(
            &["install", "espflash"],
            &[("TER_RUSTUP_URL", &site)],
            typed,
        );
        let shown = text(&out.stderr);
        assert!(out.status.success(), "{typed:?}: {shown}");
        assert!(shown.contains(question), "{shown}");
        let log = m.log();
        assert!(log.contains(init), "{log}");
        assert!(log.contains("install espflash --locked"), "{log}");
    }

    // n, or no answer at all: nothing is downloaded, and ter says how.
    for typed in ["n\n", "\u{4}"] {
        let m = Machine::new();
        let site = no_rust(&m);
        let out = m.at_terminal(
            &["install", "espflash"],
            &[("TER_RUSTUP_URL", &site)],
            typed,
        );
        let shown = text(&out.stderr);
        assert!(!out.status.success());
        assert!(shown.contains(question), "{shown}");
        assert!(shown.contains("error[rust_missing]"), "{shown}");
        assert!(!m.log().contains("rustup-init"), "{}", m.log());
    }

    // Nobody to ask: no question, nothing installed, the same error.
    let m = Machine::new();
    let site = no_rust(&m);
    let dir = tempfile::tempdir().unwrap();
    let out = m.ter_with(dir.path(), &["espflash"], &[("TER_RUSTUP_URL", &site)]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(!err.contains("[Y/n]"), "{err}");
    assert!(err.contains("error[rust_missing]"), "{err}");
    assert!(
        err.contains("pass --yes (or set TER_ASSUME_YES=1)"),
        "{err}"
    );
    assert!(m.log().is_empty(), "{}", m.log());

    // --yes, or TER_ASSUME_YES, answers for the learner.
    for (args, env) in [
        (&["espflash", "--yes"][..], &[][..]),
        (&["espflash"][..], &[("TER_ASSUME_YES", "1")][..]),
    ] {
        let m = Machine::new();
        let site = no_rust(&m);
        let mut env = env.to_vec();
        env.push(("TER_RUSTUP_URL", &site));
        let out = m.ter_with(dir.path(), args, &env);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        let said = text(&out.stdout);
        assert!(said.contains("Installing Rust with rustup"), "{said}");
        assert!(m.log().contains(init), "{}", m.log());
    }
}

#[test]
fn rustup_init_that_is_not_the_published_one_is_never_run() {
    let m = Machine::new();
    no_rust(&m);
    let site = serve(|path| {
        if path.ends_with(".sha256") {
            (
                200,
                format!("{}  rustup-init", "0".repeat(64)).as_str().into(),
            )
        } else {
            (200, RUSTUP_INIT.into())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let out = m.ter_with(
        dir.path(),
        &["espflash", "--yes"],
        &[("TER_RUSTUP_URL", &site)],
    );
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("Refused rustup-init from"), "{err}");
    assert!(!m.log().contains("rustup-init"), "{}", m.log());
}

#[test]
fn update_says_it_checks_wokwi_cli_before_it_knows_whether_it_is_newer() {
    let m = Machine::new();
    let script = "#!/bin/sh\necho wokwi-cli 0.19.1\n";
    let cli = m.root.path().join(".wokwi/bin/wokwi-cli");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let site = serve(move |_| (200, script.into()));
    let dir = tempfile::tempdir().unwrap();

    let out = m.ter_with(
        dir.path(),
        &["--update", "wokwi-cli"],
        &[("TER_WOKWI_RELEASES", &site)],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(
        said.contains("Checking wokwi-cli against its latest release.")
            && said.contains("wokwi-cli 0.19.1: already current")
            && !said.contains("downloading"),
        "{said}"
    );
}

#[test]
fn update_brings_what_cargo_installed_up_to_date_and_installs_nothing_new() {
    let m = Machine::new();
    m.cargo_installed("espflash", "espflash", "9.0.0");
    m.cargo_installed("probe-rs-tools", "probe-rs", "9.1.0");
    let dir = tempfile::tempdir().unwrap();

    let out = m.ter(dir.path(), &["--update"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        installs(&m.log())
            .into_iter()
            .filter(|l| !l.ends_with("--list"))
            .collect::<Vec<_>>(),
        [
            "cargo +stable install espflash --locked",
            "cargo +stable install probe-rs-tools --locked",
        ]
    );
    let said = text(&out.stdout);
    assert!(said.contains("espflash 9.0.0 -> 9.1.0"), "{said}");
    assert!(said.contains("probe-rs 9.1.0: already current"), "{said}");
    assert!(!said.contains("uf2"), "{said}");

    let out = m.ter(dir.path(), &["--update", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["updated"],
        serde_json::json!([
            {"tool": "espflash", "state": "current", "old": "9.1.0", "new": "9.1.0"},
            {"tool": "probe-rs", "state": "current", "old": "9.1.0", "new": "9.1.0"},
        ])
    );
}

#[test]
fn update_with_nothing_installed_does_nothing() {
    let m = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let out = m.ter(dir.path(), &["--update"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("nothing to update"),
        "{}",
        text(&out.stdout)
    );
    assert!(installs(&m.log()).iter().all(|l| l.ends_with("--list")));
}

#[test]
fn update_upgrades_ters_sim86_package() {
    let m = Machine::new();
    m.program("python3", PYTHON);
    let dir = tempfile::tempdir().unwrap();
    assert!(m.ter(dir.path(), &["sim86"]).status.success());

    let out = m.ter_with(dir.path(), &["--update"], &[("FAKE_SIM86_NEWEST", "0.2.2")]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("sim86 0.2.0 -> 0.2.2"), "{said}");
}

#[test]
fn self_update_reinstalls_ter_on_stable_then_updates_the_tools() {
    let m = Machine::new();
    // rustup with no stable toolchain: it is installed first, as --yes
    // answered.
    std::fs::write(m.root.path().join("toolchains"), "esp\n").unwrap();
    std::fs::write(m.root.path().join("newest-ter-cli"), "9.9.9").unwrap();

    let out = m.self_update(&["--yes"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let log = m.log();
    let ran: Vec<_> = log
        .lines()
        .filter(|l| !l.contains("toolchain list") && !l.ends_with("--version"))
        .collect();
    assert_eq!(
        ran,
        [
            "rustup toolchain install stable --profile minimal",
            "cargo +stable install ter-cli --locked --force",
            "new ter install --update",
        ],
        "{log}"
    );
    let said = text(&out.stdout);
    assert!(said.contains("ter is installing it"), "{said}");
    assert!(
        said.contains(&format!("ter {} -> 9.9.9", env!("CARGO_PKG_VERSION"))),
        "{said}"
    );
}

#[test]
fn self_update_builds_nothing_when_ter_is_the_newest_release() {
    let m = Machine::new();
    // No stable toolchain either: nothing is downloaded for nothing.
    std::fs::write(m.root.path().join("toolchains"), "esp\n").unwrap();
    std::fs::write(
        m.root.path().join("newest-ter-cli"),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();

    let out = m.self_update(&["--json"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let log = m.log();
    assert!(!log.contains("install ter-cli"), "{log}");
    assert!(!log.contains("toolchain install"), "{log}");
    assert!(
        text(&out.stderr).contains(&format!(
            "ter {} is the newest release.",
            env!("CARGO_PKG_VERSION")
        )),
        "{}",
        text(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"], "cargo");
    assert_eq!(v["new"], v["old"]);
    assert_eq!(v["rebuilt"], false);
    assert_eq!(v["command"], "ter install --update");
    // This ter's own `ter install --update` answered.
    assert!(v["tools"].is_object(), "{v}");
}

#[test]
fn self_update_builds_a_newer_release() {
    let m = Machine::new();
    let out = m.self_update(&["--json"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        m.log()
            .contains("cargo +stable install ter-cli --locked --force\n"),
        "{}",
        m.log()
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["new"], "9.1.0");
    assert_eq!(v["rebuilt"], true);
}

#[test]
fn self_update_that_cannot_ask_crates_io_lets_cargo_skip_a_current_ter() {
    let m = Machine::new();
    let out = m.self_update(&[], &[("TER_CRATES_INDEX", "http://127.0.0.1:1/ter-cli")]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let log = m.log();
    assert!(
        log.contains("cargo +stable install ter-cli --locked\n"),
        "{log}"
    );
    assert!(!log.contains("--force"), "{log}");
    let said = text(&out.stdout);
    assert_eq!(said.matches("Could not ask crates.io").count(), 1, "{said}");
}

#[test]
fn self_update_installs_stable_rust_with_no_question() {
    let stable = "rustup toolchain install stable --profile minimal";
    let no_stable = || {
        let m = Machine::new();
        std::fs::write(m.root.path().join("toolchains"), "esp\n").unwrap();
        m
    };

    // Nobody to ask: ter is built with stable Rust only, so it is
    // installed, and the learner is told why.
    let m = no_stable();
    let out = m.self_update(&[], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(
        said.contains(&format!(
            "ter is built with stable Rust, which is not installed: ter is installing it (`{stable}`, a few hundred MB)."
        )),
        "{said}"
    );
    let log = m.log();
    assert!(log.contains(stable), "{log}");
    assert!(
        log.contains("cargo +stable install ter-cli --locked --force"),
        "{log}"
    );

    // At a terminal, nothing is asked either.
    let m = no_stable();
    let out = m.at_terminal(&["self-update"], &[], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        !text(&out.stderr).contains("[Y/n]"),
        "{}",
        text(&out.stderr)
    );
    assert!(m.log().contains(stable), "{}", m.log());

    // --json: the line goes to stderr, stdout stays one answer.
    let m = no_stable();
    let out = m.self_update(&["--json"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("ter is installing it"),
        "{}",
        text(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["new"], "9.1.0");
}

#[test]
fn self_update_with_no_rustup_uses_the_cargo_there_and_never_a_nightly_one() {
    let m = Machine::new();
    std::fs::remove_file(m.bin().join("rustup")).unwrap();

    let out = m.self_update(&["--json"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // With no rustup there is no `+stable` to ask for: plain cargo.
    assert!(
        m.log().contains("cargo install ter-cli --locked --force\n"),
        "{}",
        m.log()
    );
    assert!(
        text(&out.stderr).contains("rustup is not installed"),
        "{}",
        text(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"], "cargo");
    assert_eq!(v["new"], "9.1.0");
    assert_eq!(v["tools"]["updated"], serde_json::json!([]));

    let m = Machine::new();
    std::fs::remove_file(m.bin().join("rustup")).unwrap();
    let out = m.self_update(
        &[],
        &[(
            "FAKE_CARGO_VERSION",
            "cargo 1.93.0-nightly (abc 2025-11-20)",
        )],
    );
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("nightly"),
        "{}",
        text(&out.stderr)
    );
    assert!(!m.log().contains("install ter-cli"), "{}", m.log());
}

/// The release target of this machine, as ter's archives name it.
fn target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        other => panic!("no release target for {other:?}"),
    }
}

fn asset(version: &str) -> String {
    format!("ter-{version}-{}.tar.gz", target())
}

fn sha256(bytes: &[u8]) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg("sha256sum 2>/dev/null || shasum -a 256")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(bytes)?;
            child.wait_with_output()
        })
        .unwrap();
    text(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn self_update_of_an_installed_ter_downloads_the_release_with_no_rust_there() {
    let m = Machine::new();
    m.without_rust();
    std::fs::write(m.root.path().join("newest-ter-cli"), "9.9.9").unwrap();
    let releases = m.releases("9.9.9", false);
    let ter = m.installer_ter();
    let dir = tempfile::tempdir().unwrap();

    let out = m.run(
        &ter,
        dir.path(),
        &["self-update", "--json"],
        &[],
        &[("TER_RELEASES_URL", &releases)],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let log = m.log();
    assert!(!log.contains("cargo") && !log.contains("rustup"), "{log}");
    // The new ter was asked its version before it moved in, then updated
    // the tools.
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "released ter --version",
            "released ter --json install --update"
        ],
        "{log}"
    );
    assert!(
        std::fs::read_to_string(&ter)
            .unwrap()
            .contains("released ter"),
        "ter was not replaced"
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"], "installer");
    assert_eq!(v["old"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["new"], "9.9.9");
    assert_eq!(v["rebuilt"], true);
    assert_eq!(
        v["command"],
        format!("{releases}/download/v9.9.9/{}", asset("9.9.9"))
    );
    assert_eq!(v["tools"]["updated"], serde_json::json!([]));
    let said = text(&out.stderr);
    assert!(said.contains("Checked its SHA-256."), "{said}");
    let note: Value =
        serde_json::from_slice(&std::fs::read(ter.with_file_name(".ter-install.json")).unwrap())
            .unwrap();
    assert_eq!(note["version"], "9.9.9");
    // Nothing left behind next to ter.
    let left: Vec<_> = std::fs::read_dir(ter.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
}

#[test]
fn self_update_refuses_a_release_archive_that_is_not_the_one_its_checksum_is_of() {
    let m = Machine::new();
    m.without_rust();
    std::fs::write(m.root.path().join("newest-ter-cli"), "9.9.9").unwrap();
    let releases = m.releases("9.9.9", true);
    let ter = m.installer_ter();
    let before = std::fs::read(&ter).unwrap();
    let dir = tempfile::tempdir().unwrap();

    let out = m.run(
        &ter,
        dir.path(),
        &["self-update"],
        &[],
        &[("TER_RELEASES_URL", &releases)],
    );
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("error[update_failed]"), "{err}");
    assert!(err.contains("Refused the download"), "{err}");
    assert!(err.contains("ter is unchanged"), "{err}");
    assert_eq!(std::fs::read(&ter).unwrap(), before);
    assert_eq!(m.log(), "", "the download ran");
}

#[test]
fn self_update_of_an_installed_ter_with_no_release_files_yet_changes_nothing() {
    let m = Machine::new();
    m.without_rust();
    std::fs::write(m.root.path().join("newest-ter-cli"), "9.9.9").unwrap();
    // The server has 9.9.8's files only.
    let releases = m.releases("9.9.8", false);
    let ter = m.installer_ter();
    let before = std::fs::read(&ter).unwrap();
    let dir = tempfile::tempdir().unwrap();

    let out = m.run(
        &ter,
        dir.path(),
        &["self-update"],
        &[],
        &[("TER_RELEASES_URL", &releases)],
    );
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(
        err.contains("ter 9.9.9 may not have its release files yet"),
        "{err}"
    );
    assert!(err.contains("install.sh | sh"), "{err}");
    assert_eq!(std::fs::read(&ter).unwrap(), before);
}

#[test]
fn self_update_of_the_newest_installed_ter_downloads_nothing() {
    let m = Machine::new();
    m.without_rust();
    std::fs::write(
        m.root.path().join("newest-ter-cli"),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    let ter = m.installer_ter();
    let dir = tempfile::tempdir().unwrap();
    let out = m.run(
        &ter,
        dir.path(),
        &["self-update", "--json"],
        // Nothing answers there: a download would fail.
        &[],
        &[("TER_RELEASES_URL", "http://127.0.0.1:1")],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"], "installer");
    assert_eq!(v["rebuilt"], false);
    assert_eq!(v["command"], "ter install --update");
    assert!(v["tools"].is_object(), "{v}");
}

#[test]
fn self_update_of_a_binstalled_ter_downloads_the_release_into_cargos_bin_folder() {
    let m = Machine::new();
    std::fs::write(m.root.path().join("newest-ter-cli"), "9.9.9").unwrap();
    let releases = m.releases("9.9.9", false);
    let ter = m.cargo_ter();
    let record = m.root.path().join("cargo-home/binstall");
    std::fs::create_dir_all(&record).unwrap();
    std::fs::write(
        record.join("crates-v1.json"),
        r#"{"name":"ter-cli","version_req":"*","current_version":"0.1.0","bins":["ter"]}"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();

    let out = m.run(
        &ter,
        dir.path(),
        &["self-update", "--json"],
        &[],
        &[("TER_RELEASES_URL", &releases)],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(!m.log().contains("cargo"), "{}", m.log());
    assert!(
        std::fs::read_to_string(&ter)
            .unwrap()
            .contains("released ter")
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"], "binstall");
    assert_eq!(v["new"], "9.9.9");
}

/// A site whose oldest accepted ter is 99.0.0.
fn site_needing_a_newer_ter() -> String {
    serve(|path| {
        if path.starts_with("/api/method/ter_courses.api.ping") {
            (
                200,
                r#"{"message": {"ok": true, "user": "learner@example.com", "server_time": "2026-12-01T12:00:00", "min_supported_version": "99.0.0", "latest_version": "99.0.0", "download_url": null, "premium": true}}"#.into(),
            )
        } else {
            (
                401,
                r#"{"message": {"error": {"code": "token_invalid", "message": "No valid device token on this request."}}}"#.into(),
            )
        }
    })
}

#[test]
fn a_ter_the_site_finds_too_old_updates_itself_and_runs_the_command_again() {
    let site = site_needing_a_newer_ter();
    let env = [("TER_SITE_URL", site.as_str()), ("TER_TOKEN", "good-token")];
    let refused = "older than the oldest version the site accepts (99.0.0): ter is updating itself now, then runs your command again.";

    // Nobody to ask, no --yes: ter cannot do anything for the learner
    // until it is updated, so it updates with no question.
    let m = Machine::new();
    let ter = m.cargo_ter();
    let dir = tempfile::tempdir().unwrap();
    let out = m.run(&ter, dir.path(), &["connect", "WXYZ-1234"], &[], &env);
    let said = text(&out.stdout);
    assert!(out.status.success(), "{said}{}", text(&out.stderr));
    assert!(said.contains(refused), "{said}");
    assert!(
        said.contains("ter is now 9.1.0: running your command again."),
        "{said}"
    );
    let log = m.log();
    let ran: Vec<_> = log
        .lines()
        .filter(|l| !l.contains("toolchain list") && !l.ends_with("--version"))
        .collect();
    assert_eq!(
        ran,
        [
            "cargo +stable install ter-cli --locked --force",
            "new ter install --update",
            "new ter connect WXYZ-1234",
        ],
        "{log}"
    );

    // At a terminal: the same, and nothing is asked.
    let m = Machine::new();
    let out = m.at_terminal(&["connect", "WXYZ-1234"], &env, "");
    let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{shown}");
    assert!(!shown.contains("[Y/n]"), "{shown}");
    assert!(
        m.log().contains("new ter connect WXYZ-1234\n"),
        "{}",
        m.log()
    );

    // --json: the lines go to stderr, stdout stays the new ter's answer.
    let m = Machine::new();
    let ter = m.cargo_ter();
    let out = m.run(
        &ter,
        dir.path(),
        &["--json", "connect", "WXYZ-1234"],
        &[],
        &env,
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains(refused), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v, serde_json::json!({"updated": []}));
    assert!(
        m.log().contains("new ter --json connect WXYZ-1234\n"),
        "{}",
        m.log()
    );

    // Once only: a command run again after an update that the site still
    // refuses stops with the site's message.
    let m = Machine::new();
    let ter = m.cargo_ter();
    let mut again = env.to_vec();
    again.push(("TER_UPDATED_FROM", "0.1.13"));
    let out = m.run(&ter, dir.path(), &["connect", "WXYZ-1234"], &[], &again);
    assert!(!out.status.success());
    let said = text(&out.stderr);
    assert!(
        said.contains(
            "older than the oldest version the site accepts (99.0.0). Run `ter self-update`."
        ),
        "{said}"
    );
    assert!(!m.log().contains("install ter-cli"), "{}", m.log());
}

/// The site, taking any ter, with `latest` the newest release.
fn site_with_a_newer_ter(latest: &'static str) -> String {
    serve(move |path| {
        if path.starts_with("/api/method/ter_courses.api.ping") {
            (
                200,
                format!(
                    r#"{{"message": {{"ok": true, "user": "learner@example.com", "server_time": "2026-12-01T12:00:00", "min_supported_version": "0.1.0", "latest_version": "{latest}", "download_url": null, "premium": true}}}}"#
                )
                .as_str()
                .into(),
            )
        } else {
            (404, "{}".into())
        }
    })
}

#[test]
fn ter_serve_checks_at_its_start_and_starts_again_updated() {
    // A ter the site no longer takes: updated with no question, and the
    // new ter serves with the same arguments.
    let site = site_needing_a_newer_ter();
    let env = [("TER_SITE_URL", site.as_str()), ("TER_TOKEN", "good-token")];
    let m = Machine::new();
    let ter = m.cargo_ter();
    let dir = tempfile::tempdir().unwrap();
    let out = m.run(&ter, dir.path(), &["serve", "--port", "8123"], &[], &env);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let log = m.log();
    assert!(
        log.contains("cargo +stable install ter-cli --locked --force"),
        "{log}"
    );
    assert!(log.ends_with("new ter serve --port 8123\n"), "{log}");

    // A newer release the site does not need yet: asked at the terminal,
    // Enter updates, and the new ter serves.
    let site = site_with_a_newer_ter("99.0.0");
    let env = [("TER_SITE_URL", site.as_str()), ("TER_TOKEN", "good-token")];
    let m = Machine::new();
    std::fs::write(m.root.path().join("newest-ter-cli"), "99.0.0").unwrap();
    let out = m.at_terminal(&["serve", "--port", "8123"], &env, "\n");
    let shown = text(&out.stderr);
    assert!(out.status.success(), "{shown}");
    assert!(
        shown.contains(&format!(
            "ter 99.0.0 is available (this is {}). Update now? [Y/n]",
            env!("CARGO_PKG_VERSION")
        )),
        "{shown}"
    );
    assert!(
        shown.contains("ter is now 99.0.0: ter serve starts again."),
        "{shown}"
    );
    assert!(
        m.log().ends_with("new ter serve --port 8123\n"),
        "{}",
        m.log()
    );
}

/// `install.sh` where there is no release to download: it ends with the
/// way that needs no release, Rust from rustup.rs and the cargo line.
#[test]
fn install_sh_with_no_release_ends_with_the_rust_route() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../install.sh");
    let site = serve(|_| (404, b"Not Found".to_vec()));
    for version in [None, Some("0.1.15")] {
        let home = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("sh");
        cmd.arg(&script)
            .env("HOME", home.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TER_RELEASES_URL", format!("{site}/releases"))
            .env_remove("TER_VERSION");
        if let Some(v) = version {
            cmd.env("TER_VERSION", v);
        }
        let out = cmd.output().unwrap();
        let err = text(&out.stderr);
        assert!(!out.status.success(), "{err}");
        assert!(err.contains("ter install: could not "), "{err}");
        let last: Vec<&str> = err.trim_end().lines().rev().take(2).collect();
        assert_eq!(
            last,
            [
                "  2. Run: cargo +stable install ter-cli --locked",
                "  1. Get Rust from https://rustup.rs, then open a new terminal.",
            ],
            "{err}"
        );
        assert!(!home.path().join(".ter").exists());
    }
}

#[test]
fn sim86_sign_in_first_says_a_free_account_is_needed_and_where_to_make_one() {
    let m = Machine::new();
    m.program("python3", PYTHON);
    let out = m.at_terminal(&["install", "sim86"], &[], "");
    let shown = text(&out.stdout) + &text(&out.stderr);
    let account = shown
        .find("a free one is enough. No account yet? Make one at https://app.sim86.com/login?login=false")
        .unwrap_or_else(|| panic!("{shown}"));
    let login = shown
        .find("ter is starting `sim86 login`")
        .unwrap_or_else(|| panic!("{shown}"));
    assert!(account < login, "{shown}");
}
