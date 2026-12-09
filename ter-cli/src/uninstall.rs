//! `ter self-uninstall`: everything ter put on this machine, removed.
//!
//! That is the tokens and keys ter stored (the device token, the Wokwi
//! token, model provider keys: in the keychain and in files), ter's config
//! folder (settings, benches), its data and cache folders (the tools it
//! installed there: the sim86 environment and anything else ter fetched),
//! sim86's own sign-in folder when ter installed sim86 (removing it signs
//! the computer out of sim86), and ter itself, the way it was installed:
//!
//! - from a release archive by `install.sh` or `install.ps1`: the program
//!   and the installers' note beside it, and `~/.ter` once it is empty;
//! - by cargo (`cargo install` or `cargo binstall`): `cargo uninstall
//!   ter-cli`, or with no cargo left, the program in cargo's bin folder
//!   and ter-cli's lines in cargo's and cargo-binstall's records;
//! - any other way: ter says where it is and leaves it.
//!
//! On Windows a running program cannot be removed, so that last step runs
//! a moment after ter has exited.
//!
//! Never removed: Rust, rustup, Python, pip's shared download cache, the
//! tools cargo installed (espflash, probe-rs, ...) and `wokwi-cli` in
//! Wokwi's own folder, which ter cannot tell from ones installed without
//! it. ter's own pip downloads go in its sim86 folder, so they go with it. The courses folder
//! holds the learner's own code: it goes only when they say so, in a
//! question of its own (default no) or with `--remove-courses`.
//!
//! ter lists what it will remove first and asks once (default no);
//! `--yes` answers. With no terminal to ask at and no `--yes`, it lists
//! and removes nothing.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::Value;
use ter_gen::install as plan;

use crate::config::{Config, config_dir};
use crate::exercises::human_bytes;
use crate::install::rustup_stable;
use crate::llm::provider::PRESETS;
use crate::output::{CliError, can_ask, print_json};
use crate::prebuilt;
use crate::self_update::{Method, PACKAGE, cargo_home, here};
use crate::sim86::TOOLS_ENV;
use crate::token_store::{Location, TokenStore};

/// What to do with the courses folder: ask (`None`), keep or remove.
pub type Courses = Option<bool>;

/// One thing on the list.
#[derive(Debug, Clone, Serialize)]
struct Item {
    what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct Failed {
    what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    error: String,
}

enum Step {
    /// A token or key in the keychain or a file.
    Secret(TokenStore),
    /// A folder of ter's, and everything in it.
    Folder(PathBuf),
    /// The learner's courses folder.
    Courses(PathBuf),
    /// ter itself.
    Program(Program),
}

/// How ter itself goes.
#[derive(Debug, Clone, PartialEq)]
enum Program {
    /// The installers' program, its note, and their folder when empty.
    Installed { exe: PathBuf },
    /// `cargo uninstall ter-cli`; `stable` puts it on rustup's stable.
    Cargo {
        exe: PathBuf,
        cargo_home: PathBuf,
        cargo: Option<PathBuf>,
        stable: bool,
    },
}

#[derive(Default, Serialize)]
struct Answer {
    /// What was to be removed (all of it, after a yes).
    planned: Vec<Item>,
    removed: Vec<Item>,
    failed: Vec<Failed>,
    /// Kept on purpose, with why.
    left: Vec<Item>,
}

/// `ter self-uninstall`.
pub fn run(json: bool, yes: bool, courses: Courses) -> Result<(), CliError> {
    let (steps, mut answer) = plan_steps()?;
    let (main, courses_step): (Vec<_>, Vec<_>) = steps
        .into_iter()
        .partition(|(_, step)| !matches!(step, Step::Courses(_)));
    answer.planned = main.iter().map(|(item, _)| item.clone()).collect();
    let courses_step = courses_step.into_iter().next();

    if !json {
        print_plan(&answer, courses_step.as_ref().map(|(i, _)| i), courses);
    }
    if answer.planned.is_empty() && courses_step.is_none() {
        if json {
            print_json(&answer);
        } else {
            println!("ter has left nothing on this machine to remove.");
        }
        return Ok(());
    }

    let asked = !yes && can_ask(json);
    if !yes && !(asked && ask_no("Remove all of this?")) {
        let mut err = CliError::new(
            "not_confirmed",
            if asked {
                "Nothing was removed.".to_string()
            } else {
                "Nothing was removed: ter asks before it removes anything, and cannot ask here. Run `ter self-uninstall --yes` to remove it.".to_string()
            },
        );
        if json {
            print_json(&answer);
            err.in_json_answer = true;
        }
        return Err(err);
    }

    let remove_courses = match (&courses_step, courses) {
        (None, _) => false,
        (Some(_), Some(remove)) => remove,
        (Some((item, _)), None) => {
            asked
                && ask_no(&format!(
                    "Also remove your courses folder {} ({})? It holds your own code.",
                    shown(item.path.as_deref()),
                    human_bytes(item.bytes.unwrap_or(0))
                ))
        }
    };

    let mut said_revoke = false;
    let mut program = None;
    let mut todo: Vec<(Item, Step)> = main;
    match courses_step {
        Some(step) if remove_courses => todo.insert(0, step),
        Some((item, _)) => answer.left.push(Item {
            what: format!("{} (your own code)", item.what),
            ..item
        }),
        None => {}
    }
    for (item, step) in todo {
        let result = match step {
            Step::Secret(store) => {
                said_revoke |= item.what.starts_with("the device token");
                store.clear().map(|_| ()).map_err(|e| e.message)
            }
            Step::Folder(dir) | Step::Courses(dir) => remove_folder(&dir),
            Step::Program(p) => {
                // Last, after every line it has to print.
                program = Some((item, p));
                continue;
            }
        };
        match result {
            Ok(()) => answer.removed.push(item),
            Err(error) => answer.failed.push(Failed {
                what: item.what,
                path: item.path,
                error,
            }),
        }
    }
    if let Some((item, p)) = program {
        match remove_program(&p, json) {
            Ok(note) => answer.removed.push(Item {
                what: match note {
                    Some(note) => format!("{} ({note})", item.what),
                    None => item.what,
                },
                ..item
            }),
            Err(error) => answer.failed.push(Failed {
                what: item.what,
                path: item.path,
                error,
            }),
        }
    }

    if json {
        print_json(&answer);
    } else {
        print_result(&answer, said_revoke);
    }
    if !answer.failed.is_empty() {
        let mut err = CliError::new(
            "uninstall_incomplete",
            "Not everything could be removed: see the list above.",
        );
        err.in_json_answer = json;
        return Err(err);
    }
    Ok(())
}

/// What there is to remove, in the order it goes, and what is left.
fn plan_steps() -> Result<(Vec<(Item, Step)>, Answer), CliError> {
    let mut steps = Vec::new();
    let mut answer = Answer::default();
    // Read before anything goes; an unreadable config.toml has the default.
    let courses_root = Config::load()
        .map(|c| c.courses_root)
        .unwrap_or_else(|_| Config::default().courses_root);

    for (what, store) in secrets()? {
        if let Ok(Some((_, location))) = store.load() {
            let path = match location {
                Location::Keychain => None,
                Location::File(p) => Some(p),
            };
            let what = match &path {
                None => format!("{what}, in the system keychain"),
                Some(_) => what,
            };
            steps.push((
                Item {
                    what,
                    path,
                    bytes: None,
                },
                Step::Secret(store),
            ));
        }
    }

    for (what, dir) in folders()? {
        if !dir.exists() {
            continue;
        }
        if !removable(&dir) {
            answer.left.push(Item {
                what: format!("{what} (it is your home folder or holds it)"),
                path: Some(dir),
                bytes: None,
            });
            continue;
        }
        steps.push((
            Item {
                what: what.into(),
                bytes: Some(size(&dir)),
                path: Some(dir.clone()),
            },
            Step::Folder(dir),
        ));
    }

    // sim86 keeps its sign-in in a folder of its own; it is ter's to
    // remove when ter installed sim86 here.
    if let Some(dir) = crate::sim86::home()
        .ok()
        .filter(|home| home.exists())
        .and(crate::sim86::config_home())
        .filter(|dir| dir.is_dir() && removable(dir))
    {
        steps.push((
            Item {
                what: "sim86's sign-in (removing it signs this computer out of sim86)".into(),
                bytes: Some(size(&dir)),
                path: Some(dir.clone()),
            },
            Step::Folder(dir),
        ));
    }

    if courses_root.is_dir() {
        if removable(&courses_root) {
            steps.push((
                Item {
                    what: "your courses folder".into(),
                    bytes: Some(size(&courses_root)),
                    path: Some(courses_root.clone()),
                },
                Step::Courses(courses_root),
            ));
        } else {
            answer.left.push(Item {
                what: "your courses folder (it is your home folder or holds it)".into(),
                path: Some(courses_root),
                bytes: None,
            });
        }
    }

    let here = here();
    match program(here.exe.clone(), &here.method) {
        Some(p) => {
            let exe = match &p {
                Program::Installed { exe } | Program::Cargo { exe, .. } => exe.clone(),
            };
            let what = match &p {
                Program::Installed { .. } => "ter, installed from a release".to_string(),
                Program::Cargo {
                    cargo: Some(_),
                    stable,
                    ..
                } => format!(
                    "ter, by `cargo {}uninstall {PACKAGE}`",
                    if *stable { "+stable " } else { "" }
                ),
                Program::Cargo { cargo: None, .. } => {
                    "ter, and cargo's record of it (cargo is not installed)".to_string()
                }
            };
            steps.push((
                Item {
                    what,
                    bytes: std::fs::metadata(&exe).ok().map(|m| m.len()),
                    path: Some(exe),
                },
                Step::Program(p),
            ));
        }
        None => answer.left.push(Item {
            what: "ter itself: it was not installed by ter's installer or by cargo, so remove it yourself".into(),
            path: here.exe,
            bytes: None,
        }),
    }

    if let Some(wokwi) = crate::sim::home_bin()
        .map(|d| d.join(format!("wokwi-cli{}", std::env::consts::EXE_SUFFIX)))
        .filter(|p| p.is_file())
    {
        answer.left.push(Item {
            what: "wokwi-cli, in Wokwi's own folder (ter cannot tell whether it put it there)"
                .into(),
            path: Some(wokwi),
            bytes: None,
        });
    }
    if let Some(cache) = pip_cache().filter(|p| p.is_dir()) {
        answer.left.push(Item {
            what: "pip's download cache, shared with all your other pip use (older ter put sim86's download there; `pip cache purge` empties it)".into(),
            path: Some(cache),
            bytes: None,
        });
    }
    Ok((steps, answer))
}

/// pip's own download cache, where pip puts it by default.
fn pip_cache() -> Option<PathBuf> {
    let cache = directories::BaseDirs::new()?.cache_dir().join("pip");
    Some(if cfg!(windows) {
        cache.join("Cache")
    } else {
        cache
    })
}

/// The tokens and keys ter keeps, by what they are.
fn secrets() -> Result<Vec<(String, TokenStore)>, CliError> {
    let mut stores = vec![
        ("the device token".to_string(), TokenStore::open()?),
        ("your Wokwi token".to_string(), TokenStore::open_wokwi()?),
    ];
    for preset in PRESETS {
        stores.push((
            format!("your {} key", preset.name),
            TokenStore::open_llm(preset.name)?,
        ));
    }
    Ok(stores)
}

/// ter's own folders: its config folder, and its data and cache folders
/// (`TER_TOOLS_DIR` in their place when set). One inside another is
/// removed with it.
fn folders() -> Result<Vec<(&'static str, PathBuf)>, CliError> {
    let mut found = vec![("ter's settings, tokens and benches", config_dir()?)];
    if let Some(tools) = std::env::var_os(TOOLS_ENV).filter(|d| !d.is_empty()) {
        found.push(("the tools ter installed", PathBuf::from(tools)));
    } else if let Some(dirs) =
        directories::ProjectDirs::from("com", "The Embedded Rustacean", "ter")
    {
        found.push(("the tools and data ter keeps", dirs.data_local_dir().into()));
        found.push(("the tools and data ter keeps", dirs.data_dir().into()));
        found.push(("ter's cache", dirs.cache_dir().into()));
    }
    let mut kept: Vec<(&'static str, PathBuf)> = Vec::new();
    for (what, dir) in found {
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        if kept.iter().any(|(_, k)| dir.starts_with(k)) {
            continue;
        }
        kept.retain(|(_, k)| !k.starts_with(&dir));
        kept.push((what, dir));
    }
    Ok(kept)
}

/// How this ter goes, or `None` when it is not ter's to remove.
fn program(exe: Option<PathBuf>, method: &Method) -> Option<Program> {
    let exe = exe?;
    match method {
        Method::Installer => Some(Program::Installed { exe }),
        Method::Cargo | Method::Path(_) | Method::Binstall => {
            let cargo = plan::find_program("cargo");
            Some(Program::Cargo {
                exe,
                cargo_home: cargo_home()?,
                stable: cargo.is_some() && rustup_stable() == Some(true),
                cargo,
            })
        }
        Method::Other => None,
    }
}

/// Whether `dir` may be removed: not the home folder, not a folder that
/// holds it, not a root.
fn removable(dir: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let dir = canon(dir);
    if dir.parent().is_none() {
        return false;
    }
    match directories::BaseDirs::new() {
        Some(d) => !canon(d.home_dir()).starts_with(&dir),
        None => true,
    }
}

/// The bytes in `path`, not following links.
fn size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|e| size(&e.path())).sum())
        .unwrap_or(0)
}

fn remove_folder(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn remove_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Remove ter itself. `Ok` with a note when it is left to happen after
/// ter exits.
fn remove_program(p: &Program, json: bool) -> Result<Option<String>, String> {
    match p {
        Program::Installed { exe } => {
            let dir = exe.parent().map(Path::to_path_buf);
            if let Some(dir) = &dir {
                remove_file(&dir.join(prebuilt::MARKER))?;
            }
            if cfg!(windows) {
                remove_file(&prebuilt::aside(exe)).ok();
                let mut line = format!("del /f /q \"{}\"", exe.display());
                if let Some(dir) = &dir
                    && is_installers_folder(dir)
                {
                    line.push_str(&format!(" & rmdir \"{}\"", dir.display()));
                    if let Some(top) = dir.parent() {
                        line.push_str(&format!(" & rmdir \"{}\"", top.display()));
                    }
                }
                return after_exit(&line).map(|()| Some("as ter exits".into()));
            }
            remove_file(exe)?;
            if let Some(dir) = &dir
                && is_installers_folder(dir)
            {
                // Only when empty: anything else in them is not ter's.
                std::fs::remove_dir(dir).ok();
                if let Some(top) = dir.parent() {
                    std::fs::remove_dir(top).ok();
                }
            }
            Ok(None)
        }
        Program::Cargo {
            exe,
            cargo_home,
            cargo,
            stable,
        } => {
            let record = cargo_home.join("binstall").join("crates-v1.json");
            if let Some(cargo) = cargo {
                let mut args: Vec<&str> = Vec::new();
                if *stable {
                    args.push("+stable");
                }
                args.extend(["uninstall", PACKAGE]);
                if cfg!(windows) {
                    let line = format!("\"{}\" {}", cargo.display(), args.join(" "));
                    forget_binstalled(&record)?;
                    return after_exit(&line).map(|()| Some("as ter exits".into()));
                }
                let mut command = Command::new(cargo);
                command
                    .args(&args)
                    .current_dir(std::env::temp_dir())
                    .stdin(Stdio::null());
                if json {
                    command.stdout(std::io::stderr());
                }
                let ran = command.status().map_err(|e| e.to_string())?;
                if !ran.success() {
                    return Err(format!("`cargo {}` failed ({ran})", args.join(" ")));
                }
                forget_binstalled(&record)?;
                return Ok(None);
            }
            forget_cargo(cargo_home)?;
            forget_binstalled(&record)?;
            if cfg!(windows) {
                let line = format!("del /f /q \"{}\"", exe.display());
                return after_exit(&line).map(|()| Some("as ter exits".into()));
            }
            remove_file(exe)?;
            Ok(None)
        }
    }
}

/// Whether `dir` is the installers' own `~/.ter/bin`, which ter may
/// remove once it is empty.
fn is_installers_folder(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| n == "bin")
        && dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == ".ter")
}

/// Run the `cmd.exe` line `line` a few seconds from now, once this ter has
/// exited and Windows lets its program go.
fn after_exit(line: &str) -> Result<(), String> {
    let mut command = Command::new("cmd.exe");
    let full = format!("/d /c ping -n 3 127.0.0.1 >nul & {line}");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | DETACHED_PROCESS
        command
            .creation_flags(0x0800_0000 | 0x0000_0008)
            .raw_arg(&full);
    }
    #[cfg(not(windows))]
    command.arg(&full);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start cmd.exe to remove it after ter exits: {e}"))
}

/// Remove ter-cli from cargo's records, as `cargo uninstall` would.
fn forget_cargo(cargo_home: &Path) -> Result<(), String> {
    let v1 = cargo_home.join(".crates.toml");
    if let Ok(text) = std::fs::read_to_string(&v1) {
        let mut table: toml::Table =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", v1.display()))?;
        if let Some(toml::Value::Table(installs)) = table.get_mut("v1") {
            installs.retain(|key, _| !is_ter_key(key));
        }
        let text = toml::to_string(&table).map_err(|e| e.to_string())?;
        std::fs::write(&v1, text).map_err(|e| format!("{}: {e}", v1.display()))?;
    }
    let v2 = cargo_home.join(".crates2.json");
    if let Ok(text) = std::fs::read_to_string(&v2) {
        let mut record: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", v2.display()))?;
        if let Some(installs) = record.get_mut("installs").and_then(Value::as_object_mut) {
            installs.retain(|key, _| !is_ter_key(key));
        }
        let text = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        std::fs::write(&v2, text).map_err(|e| format!("{}: {e}", v2.display()))?;
    }
    Ok(())
}

/// Whether a key of cargo's records (`ter-cli 0.1.0 (registry+...)`) is
/// ter-cli's.
fn is_ter_key(key: &str) -> bool {
    key.strip_prefix(PACKAGE)
        .is_some_and(|rest| rest.starts_with(' '))
}

/// Remove ter-cli from cargo-binstall's record: JSON objects one after
/// another, each with the crate's `name`.
fn forget_binstalled(record: &Path) -> Result<(), String> {
    let Ok(text) = std::fs::read_to_string(record) else {
        return Ok(());
    };
    let kept = without_ter(&text);
    if kept != text {
        std::fs::write(record, kept).map_err(|e| format!("{}: {e}", record.display()))?;
    }
    Ok(())
}

fn without_ter(record: &str) -> String {
    let items: Vec<Value> = serde_json::Deserializer::from_str(record)
        .into_iter::<Value>()
        .map_while(Result::ok)
        .flat_map(|v| match v {
            Value::Array(items) => items,
            other => vec![other],
        })
        .collect();
    if !items.iter().any(|v| v["name"] == PACKAGE) {
        return record.to_string();
    }
    items
        .iter()
        .filter(|v| v["name"] != PACKAGE)
        .map(|v| v.to_string() + "\n")
        .collect()
}

fn shown(path: Option<&Path>) -> String {
    path.map_or_else(String::new, |p| p.display().to_string())
}

fn line(item: &Item) -> String {
    let mut text = format!("  {}", item.what);
    if let Some(path) = &item.path {
        text.push_str(&format!(": {}", path.display()));
    }
    if let Some(bytes) = item.bytes {
        text.push_str(&format!(" ({})", human_bytes(bytes)));
    }
    text
}

fn print_plan(answer: &Answer, courses: Option<&Item>, choice: Courses) {
    if !answer.planned.is_empty() {
        println!("ter self-uninstall removes:");
        for item in &answer.planned {
            println!("{}", line(item));
        }
    }
    if let Some(item) = courses {
        let how = match choice {
            Some(true) => "removed too (--remove-courses)",
            Some(false) => "kept (--keep-courses)",
            None => "kept unless you say so after this",
        };
        println!("Your courses folder, with your own code, is {how}:");
        println!("{}", line(item));
    }
    if !answer.left.is_empty() {
        println!("Left as it is:");
        for item in &answer.left {
            println!("{}", line(item));
        }
    }
    println!(
        "Never removed: Rust, rustup, Python, pip's cache, the tools cargo installed and wokwi-cli in Wokwi's own folder."
    );
}

fn print_result(answer: &Answer, said_revoke: bool) {
    if !answer.removed.is_empty() {
        println!("Removed:");
        for item in &answer.removed {
            println!("{}", line(item));
        }
    }
    if !answer.failed.is_empty() {
        println!("Could not remove:");
        for f in &answer.failed {
            let mut text = format!("  {}", f.what);
            if let Some(path) = &f.path {
                text.push_str(&format!(": {}", path.display()));
            }
            println!("{text} ({})", f.error);
        }
    }
    if said_revoke {
        println!(
            "To cut the device token off on the site too, revoke this device on your Devices page."
        );
    }
    if std::env::var("TER_TOKEN").is_ok_and(|t| !t.is_empty()) {
        eprintln!("note: TER_TOKEN is still set in this shell.");
    }
}

/// Ask `question` on stderr. Only `y` or `yes` is yes: Enter, anything
/// else or no answer is no.
fn ask_no(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    std::io::stderr().flush().ok();
    let mut answer = String::new();
    match std::io::stdin().lock().read_line(&mut answer) {
        Ok(0) | Err(_) => {
            eprintln!();
            false
        }
        Ok(_) => matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ter_clis_lines_leave_the_records() {
        assert!(is_ter_key("ter-cli 0.1.14 (registry+https://x)"));
        assert!(!is_ter_key("ter-cli-other 1.0.0 (registry+https://x)"));
        assert!(!is_ter_key("ripgrep 14.1.0 (registry+https://x)"));

        let record =
            "{\"name\":\"ripgrep\",\"bins\":[\"rg\"]}\n{\"name\":\"ter-cli\",\"bins\":[\"ter\"]}\n";
        assert_eq!(
            without_ter(record),
            "{\"bins\":[\"rg\"],\"name\":\"ripgrep\"}\n"
        );
        let other = "{\"name\":\"ripgrep\"}";
        assert_eq!(without_ter(other), other, "left exactly as it was");
        assert_eq!(without_ter("not json"), "not json");
    }

    #[test]
    fn cargos_records_lose_ter_cli_and_keep_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".crates.toml"),
            "[v1]\n\"ripgrep 14.1.0 (registry+x)\" = [\"rg\"]\n\"ter-cli 0.1.14 (registry+x)\" = [\"ter\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".crates2.json"),
            r#"{"installs": {"ripgrep 14.1.0 (registry+x)": {}, "ter-cli 0.1.14 (registry+x)": {"bins": ["ter"]}}}"#,
        )
        .unwrap();
        forget_cargo(dir.path()).unwrap();
        let v1 = std::fs::read_to_string(dir.path().join(".crates.toml")).unwrap();
        let v2 = std::fs::read_to_string(dir.path().join(".crates2.json")).unwrap();
        assert!(v1.contains("ripgrep") && !v1.contains("ter-cli"), "{v1}");
        assert!(v2.contains("ripgrep") && !v2.contains("ter-cli"), "{v2}");
        // No records at all is not an error.
        forget_cargo(&dir.path().join("none")).unwrap();
    }

    #[test]
    fn a_root_is_never_removable() {
        assert!(!removable(Path::new("/")));
        let dir = tempfile::tempdir().unwrap();
        assert!(removable(dir.path()));
    }

    #[test]
    fn only_the_installers_own_folder_is_theirs() {
        assert!(is_installers_folder(Path::new("/home/me/.ter/bin")));
        assert!(!is_installers_folder(Path::new("/home/me/bin")));
        assert!(!is_installers_folder(Path::new("/opt/ter/bin")));
    }

    #[test]
    fn size_counts_every_file_below() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b");
        std::fs::create_dir_all(&file).unwrap();
        std::fs::write(file.join("x"), [0u8; 10]).unwrap();
        std::fs::write(dir.path().join("a/y"), [0u8; 5]).unwrap();
        assert_eq!(size(dir.path()), 15);
    }
}
