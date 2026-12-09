//! `ter ex`: list, fetch, clean and remove exercises.

use std::path::{Path, PathBuf};

use serde::Serialize;
use ter_sdk::exercise::default_modes;
use ter_sdk::project::{self, Fetched, Freed, Layout, Refreshed, Scaffold, TerToml};
use ter_sdk::{Exercise, dev};
use ter_telemetry::sim86;

use crate::config::Config;
use crate::output::{CliError, print_json};
use crate::pagesync;
use crate::session::Session;

/// Where exercises go when the account can fetch one that is not in any of
/// its enrolled courses (staff pass the enrolment check everywhere).
const UNLISTED_COURSE: &str = "unlisted";

fn layout() -> Result<Layout, CliError> {
    Ok(Layout::new(Config::load()?.courses_root))
}

#[derive(Serialize)]
struct ListedCourse<'a> {
    course_id: &'a str,
    title: &'a str,
    exercises: Vec<Listed<'a>>,
}

#[derive(Serialize)]
struct Listed<'a> {
    exercise_id: &'a str,
    lesson_id: &'a str,
    lesson_title: &'a str,
    target: &'a str,
    kind: &'a str,
    locked: bool,
    completed: bool,
    /// The folder it was fetched to, if it has been.
    fetched: Option<PathBuf>,
}

pub async fn list(session: &Session, course: Option<&str>, json: bool) -> Result<(), CliError> {
    // The ping is only for the newer-version line; its failure is not ours.
    let (enrollments, _) = tokio::join!(session.client.enrollments(), session.client.ping());
    let enrollments = enrollments?;
    if let Some(wanted) = course
        && !enrollments.courses.iter().any(|c| c.course_id == wanted)
    {
        let enrolled: Vec<_> = enrollments
            .courses
            .iter()
            .map(|c| c.course_id.as_str())
            .collect();
        return Err(CliError::new(
            "not_enrolled",
            format!(
                "You are not enrolled in {wanted}. Your courses: {}.",
                if enrolled.is_empty() {
                    "none".into()
                } else {
                    enrolled.join(", ")
                }
            ),
        ));
    }
    let fetched = layout()?.exercises().unwrap_or_default();
    let fetched_dir = |id: &str| {
        fetched
            .iter()
            .find(|f| f.ter.exercise == id)
            .map(|f| f.dir.clone())
    };

    let courses: Vec<ListedCourse> = enrollments
        .courses
        .iter()
        .filter(|c| course.is_none_or(|wanted| c.course_id == wanted))
        .map(|c| ListedCourse {
            course_id: &c.course_id,
            title: &c.title,
            exercises: c
                .lessons
                .iter()
                .flat_map(|l| l.all_exercises().map(move |e| (l, e)))
                .map(|(l, e)| Listed {
                    exercise_id: &e.exercise_id,
                    lesson_id: &l.lesson_id,
                    lesson_title: &l.title,
                    target: &e.target,
                    kind: &e.kind,
                    locked: l.locked,
                    completed: l.completed,
                    fetched: fetched_dir(&e.exercise_id),
                })
                .collect(),
        })
        .collect();

    if json {
        print_json(&serde_json::json!({ "courses": courses }));
        return Ok(());
    }
    if courses.is_empty() {
        println!("You are not enrolled in any course with exercises.");
    }
    for (i, c) in courses.iter().enumerate() {
        if i > 0 {
            println!();
        }
        println!("{} ({})", c.title, c.course_id);
        if c.exercises.is_empty() {
            println!("  no exercises");
        }
        let width = c
            .exercises
            .iter()
            .map(|e| e.exercise_id.len())
            .max()
            .unwrap_or(0);
        for e in &c.exercises {
            let state = if e.completed {
                "done"
            } else if e.locked {
                "locked"
            } else {
                "open"
            };
            let here = if e.fetched.is_some() { "  fetched" } else { "" };
            println!(
                "  {state:<6}  {:<width$}  {}{here}",
                e.exercise_id, e.lesson_title
            );
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct FetchedOut<'a> {
    exercise: &'a str,
    title: &'a str,
    course: &'a str,
    target: &'a str,
    path: &'a Path,
    modes: &'a [String],
    mode: &'a str,
    runner: &'a str,
    files: usize,
    dev: bool,
    /// For a folder fetched before: the site's files it rewrote. The
    /// learner's `src/` is never among them.
    #[serde(skip_serializing_if = "Option::is_none")]
    updated: Option<&'a [PathBuf]>,
    /// For a folder fetched before: the site's files it deleted because
    /// the site no longer sends them.
    #[serde(skip_serializing_if = "Option::is_none")]
    removed: Option<&'a [PathBuf]>,
    /// The account's code from the lesson page, when it has some and the
    /// fetch put it in `src/` or found it newer than `src/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    page_code: Option<PageCodeOut>,
}

#[derive(Serialize)]
struct PageCodeOut {
    /// When the lesson page saved it, in ms since the epoch.
    saved_at_ms: u64,
    /// The files of `src/` it rewrote.
    written: Vec<String>,
    /// Where the code it replaced went, when it replaced code edited here.
    #[serde(skip_serializing_if = "Option::is_none")]
    backup: Option<PathBuf>,
    /// Left out of `src/` because the folder was fetched before: newer
    /// than `src/`, and `--page-code` puts it there.
    newer: bool,
}

/// From the site, or with `dev` from a curriculum checkout. A new folder
/// gets the account's code from the lesson page over the starter; a folder
/// fetched before keeps its `src/`, unless `page_code` asks for the
/// account's code.
pub async fn fetch(
    id: &str,
    dir: Option<PathBuf>,
    dev: Option<&Path>,
    page_code: bool,
    json: bool,
) -> Result<(), CliError> {
    let (session, (exercise, course, modes, lesson)) = match dev {
        Some(checkout) => {
            let d = dev::load(checkout, id)?;
            (None, (d.exercise, d.course, d.modes, None))
        }
        None => {
            let session = Session::open()?;
            let fetched = fetch_from_site(&session, id)
                .await
                .map_err(|e| session.forget_dead_token(e))?;
            (Some(session), fetched)
        }
    };
    let mut scaffold = Scaffold::check(&exercise)?;
    scaffold.dev = dev.is_some();
    let dest = match dir {
        Some(d) => d,
        None => layout()?.exercise_dir(&course, &exercise.exercise_id),
    };
    // Fetched here before: bring the site's files up to date instead.
    let (Fetched { dir, ter }, refreshed) = match TerToml::load(&dest) {
        Ok(ter) if ter.exercise == exercise.exercise_id => {
            let refreshed = scaffold.refresh(&dest, modes)?;
            let ter = TerToml::load(&dest)?;
            (Fetched { dir: dest, ter }, Some(refreshed))
        }
        _ => (scaffold.write(&dest, &course, modes)?, None),
    };
    pagesync::note_starter(&dir, &exercise, lesson.as_deref(), refreshed.is_none())?;
    let from_page = match &session {
        Some(session) => {
            take_page_code(session, &dir, &exercise, refreshed.is_none(), page_code).await?
        }
        None => None,
    };

    if json {
        print_json(&FetchedOut {
            exercise: &ter.exercise,
            title: &exercise.title,
            course: &ter.course,
            target: &ter.target,
            path: &dir,
            modes: &ter.modes,
            mode: &ter.mode,
            runner: &scaffold.runner,
            files: scaffold.files.len(),
            dev: dev.is_some(),
            updated: refreshed.as_ref().map(|r| r.updated.as_slice()),
            removed: refreshed.as_ref().map(|r| r.removed.as_slice()),
            page_code: from_page,
        });
        return Ok(());
    }
    match &refreshed {
        None => {
            println!("Fetched {} ({})", exercise.title, ter.exercise);
            println!("  into    {}", dir.display());
        }
        Some(refreshed) => {
            println!("{} ({}) was fetched before.", exercise.title, ter.exercise);
            println!("  in      {}", dir.display());
            println!("  {}", updated_line(refreshed));
        }
    }
    if let Some(code) = &from_page {
        let when = pagesync::when(code.saved_at_ms);
        if code.newer {
            println!(
                "Your code on the lesson page (saved {when}) is newer than src/ here. `ter ex fetch {} --page-code` puts it in src/, after a backup of yours.",
                ter.exercise
            );
        } else if code.written.is_empty() {
            println!("src/ already holds your code from the lesson page (saved {when}).");
        } else {
            println!("Your code from the lesson page (saved {when}) is in src/.");
            if let Some(backup) = &code.backup {
                println!(
                    "  Your code before it is in {}.",
                    pagesync::display_path(backup)
                );
            }
        }
    } else if page_code && refreshed.is_some() {
        println!("Your account has no code from the lesson page for this exercise.");
    }
    println!("  course  {}", ter.course);
    println!("  target  {}", ter.target);
    println!("  modes   {}", ter.modes.join(", "));
    // Which run completes it, by the rule `ter ex show` uses; a folder
    // whose check cannot be read keeps the plain build line.
    let shown = from_folder(dir.clone()).and_then(describe).ok();
    let on_board = shown
        .as_ref()
        .is_none_or(|s| !s.has_check || s.passes_in.contains(&"hardware"));
    if let Some(shown) = shown.filter(|s| s.has_check) {
        println!("{}", shown.summary);
    }
    println!("{}", build_line(&dir, &scaffold.runner, on_board));
    Ok(())
}

/// How to build the fetched folder. One program: `cargo run` builds it
/// and runs the runner, when a run on a board can pass it (`on_board`);
/// else `cargo build` only builds it. A program per board (check.yaml
/// `programs`): plain `cargo run` would ask which one, so `cargo build`
/// builds them all and `ter run` puts each on its board.
fn build_line(dir: &Path, runner: &str, on_board: bool) -> String {
    let programs = std::fs::read_to_string(dir.join(crate::run::CHECK_YAML))
        .ok()
        .and_then(|text| ter_check::CheckFile::parse(&text).ok())
        .map(|file| file.programs)
        .unwrap_or_default();
    programs_line(&programs).unwrap_or_else(|| {
        if on_board {
            format!("`cargo run` in that folder builds it and runs `{runner}`.")
        } else {
            "`cargo build` in that folder builds it.".into()
        }
    })
}

/// The build line for a program per board, `None` for one program.
fn programs_line(programs: &[(String, String)]) -> Option<String> {
    if programs.is_empty() {
        return None;
    }
    let each: Vec<String> = programs
        .iter()
        .map(|(board, bin)| format!("`{bin}` for board {board}"))
        .collect();
    let all = if programs.len() == 2 {
        "both programs"
    } else {
        "every program"
    };
    Some(format!(
        "`cargo build` in that folder builds {all} ({}); `ter run` runs each on its board.",
        each.join(", ")
    ))
}

/// Fetch `id` from the site into its course folder, as `ter ex fetch <id>`
/// does, and return the folder.
pub async fn fetch_into_courses(session: &Session, id: &str) -> Result<PathBuf, CliError> {
    let (exercise, course, modes, lesson) = fetch_from_site(session, id).await?;
    let scaffold = Scaffold::check(&exercise)?;
    let dest = layout()?.exercise_dir(&course, &exercise.exercise_id);
    let dir = scaffold.write(&dest, &course, modes)?.dir;
    pagesync::note_starter(&dir, &exercise, lesson.as_deref(), true)?;
    Ok(dir)
}

/// The account's code from the lesson page for the folder `dir`. A new
/// folder (`fresh`) gets it over the starter; a folder fetched before gets
/// it with `take` (after a backup of code edited here), and otherwise is
/// only told when it is newer than `src/` and differs. `None` when the
/// account has none, or none that `src/` lacks.
async fn take_page_code(
    session: &Session,
    dir: &Path,
    exercise: &Exercise,
    fresh: bool,
    take: bool,
) -> Result<Option<PageCodeOut>, CliError> {
    let Some(draft) = pagesync::account_draft(&session.client, dir).await else {
        return Ok(None);
    };
    let code = pagesync::with_draft(&pagesync::starter_set(exercise), &draft);
    let differs = pagesync::differs(dir, &code);
    let mut out = PageCodeOut {
        saved_at_ms: draft.at,
        written: Vec::new(),
        backup: None,
        newer: false,
    };
    if fresh || take {
        if differs {
            if !fresh {
                out.backup = pagesync::backup_if_lost(dir, &code, std::time::SystemTime::now())?;
            }
            out.written = pagesync::put_draft(dir, &code, &draft)?;
        } else if fresh {
            return Ok(None);
        }
        return Ok(Some(out));
    }
    let paths: Vec<String> = code.keys().cloned().collect();
    if differs && draft.at > pagesync::changed_at_ms(dir, &paths) {
        out.newer = true;
        return Ok(Some(out));
    }
    Ok(None)
}

/// Rewrite the site's files in the exercise folder `dir` from what the
/// site serves now, before a run: everything but the learner's `src/`
/// (see [`Scaffold::refresh`]), deleting the ones the site no longer
/// sends. Returns what it changed. A folder
/// fetched with `--dev`, a site that does not hand the exercise over and a
/// scaffold ter cannot write leave the folder as it is; the run goes on with
/// it, and its own calls to the site say what is wrong.
pub async fn refresh(session: &Session, dir: &Path) -> Result<Refreshed, CliError> {
    let Ok(ter) = TerToml::load(dir) else {
        return Ok(Refreshed::default());
    };
    if ter.dev {
        return Ok(Refreshed::default());
    }
    let Ok(exercise) = session.client.exercise(&ter.exercise).await else {
        return Ok(Refreshed::default());
    };
    let Ok(scaffold) = Scaffold::check(&exercise) else {
        return Ok(Refreshed::default());
    };
    let modes = exercise.modes.clone().unwrap_or_else(default_modes);
    let refreshed = match scaffold.refresh(dir, modes) {
        Err(e) if e.code == "bad_scaffold" => return Ok(Refreshed::default()),
        Err(e) => return Err(e.into()),
        Ok(refreshed) => refreshed,
    };
    pagesync::note_starter(dir, &exercise, None, false)?;
    Ok(refreshed)
}

/// The one line that says which of the site's files changed and which it
/// deleted.
pub fn updated_line(refreshed: &Refreshed) -> String {
    if refreshed.is_empty() {
        return "Its files from the site are up to date.".into();
    }
    let list = |files: &[PathBuf]| -> String {
        let names: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
        names.join(", ")
    };
    let mut parts = Vec::new();
    if !refreshed.updated.is_empty() {
        parts.push(list(&refreshed.updated));
    }
    if !refreshed.removed.is_empty() {
        parts.push(format!("removed {}", list(&refreshed.removed)));
    }
    format!("Updated from the site: {}.", parts.join("; "))
}

/// The folder `id` was fetched to, if it was.
pub fn fetched_dir(id: &str) -> Result<Option<PathBuf>, CliError> {
    Ok(layout()?
        .exercises()
        .unwrap_or_default()
        .into_iter()
        .find(|f| f.ter.exercise == id)
        .map(|f| f.dir))
}

/// The exercise, its course, the modes it allows and the lesson it is on.
async fn fetch_from_site(
    session: &Session,
    id: &str,
) -> Result<(Exercise, String, Vec<String>, Option<String>), CliError> {
    // The site decides whether this account may have it (`not_enrolled`,
    // `locked`), so ask for the exercise before anything else.
    let exercise = match session.client.exercise(id).await {
        Err(e) if e.code() == "locked" => {
            let mut err = CliError::from(e);
            if let Ok(enrollments) = session.client.enrollments().await
                && let Some(line) = first_line(&enrollments, id, &err.message)
            {
                err.message = format!("{} {line}", err.message);
            }
            return Err(err);
        }
        answer => answer?,
    };
    // The ping is only for the newer-version line; its failure is not ours.
    let (enrollments, _) = tokio::join!(session.client.enrollments(), session.client.ping());
    let enrollments = enrollments?;
    let course = enrollments
        .course_of(&exercise.exercise_id)
        .map(|c| c.course_id.clone())
        .unwrap_or_else(|| UNLISTED_COURSE.into());
    // A site that does not say which modes an exercise allows: allow both
    // and let the site's `mode_not_allowed` on `run` be the check.
    let modes = exercise.modes.clone().unwrap_or_else(default_modes);
    let lesson = enrollments
        .lesson_of(&exercise.exercise_id)
        .map(|l| l.lesson_id.clone());
    Ok((exercise, course, modes, lesson))
}

/// For a locked exercise, the one to finish first, the way the site picks
/// it: the first lesson before it in its course that has an exercise and
/// is not complete. `None` when there is none or the site's `message`
/// already names it.
fn first_line(enrollments: &ter_sdk::Enrollments, id: &str, message: &str) -> Option<String> {
    let course = enrollments.course_of(id)?;
    let (lesson, first) = course
        .lessons
        .iter()
        .take_while(|l| !l.all_exercises().any(|e| e.exercise_id == id))
        .filter(|l| !l.completed)
        .find_map(|l| l.all_exercises().next().map(|e| (l, e)))?;
    if message.contains(&lesson.title) {
        return None;
    }
    Some(format!(
        "The one to finish first is {} (\"{}\"): `ter ex fetch {}`.",
        first.exercise_id, lesson.title, first.exercise_id
    ))
}

/// What to clean: one exercise, one course, or everything.
pub enum CleanScope {
    Here,
    Exercise(String),
    Course(String),
    All,
}

#[derive(Serialize)]
struct CleanedOut {
    cleaned: Vec<PathBuf>,
    freed_bytes: u64,
    removed_dirs: u32,
}

pub fn clean(scope: CleanScope, json: bool) -> Result<(), CliError> {
    let layout = layout()?;
    let mut freed = Freed::default();
    let mut cleaned = Vec::new();
    let mut note = None;
    match scope {
        CleanScope::Here | CleanScope::Exercise(_) => {
            let dir = match scope {
                CleanScope::Exercise(id) => layout.find(&id)?.dir,
                _ => here()?,
            };
            freed += project::clean_exercise(&dir)?;
            let course = project::TerToml::load(&dir)?.course;
            note = Some(format!(
                "The course's shared build cache stays; `ter ex clean --course {course}` drops it."
            ));
            cleaned.push(dir);
        }
        CleanScope::Course(course) => {
            let dir = layout.course_dir(&course);
            if !dir.is_dir() {
                return Err(CliError::new(
                    "not_fetched",
                    format!("No course folder {}.", dir.display()),
                ));
            }
            freed += project::clean_course(&dir)?;
            cleaned.push(dir);
        }
        CleanScope::All => {
            for dir in layout.course_dirs()? {
                freed += project::clean_course(&dir)?;
                cleaned.push(dir);
            }
        }
    }

    if json {
        print_json(&CleanedOut {
            cleaned,
            freed_bytes: freed.bytes,
            removed_dirs: freed.dirs,
        });
        return Ok(());
    }
    if cleaned.is_empty() {
        println!("Nothing fetched under {}.", layout.root.display());
    } else if freed.dirs == 0 {
        println!("Nothing to clean.");
    } else {
        println!("Freed {}.", human_bytes(freed.bytes));
    }
    if let Some(note) = note {
        println!("{note}");
    }
    Ok(())
}

pub fn remove(id: &str, force: bool, json: bool) -> Result<(), CliError> {
    let fetched = layout()?.find(id)?;
    let edited = fetched.is_edited()?;
    let freed = project::remove_exercise(&fetched, force)?;
    if json {
        print_json(&serde_json::json!({
            "removed": fetched.dir,
            "edited": edited,
            "freed_bytes": freed.bytes,
        }));
    } else {
        println!(
            "Removed {} ({}).",
            fetched.dir.display(),
            human_bytes(freed.bytes)
        );
    }
    Ok(())
}

fn here() -> Result<PathBuf, CliError> {
    let cwd = std::env::current_dir()
        .map_err(|e| CliError::new("io_error", format!("No current directory: {e}")))?;
    project::enclosing_exercise(&cwd).ok_or_else(|| {
        CliError::new(
            "not_an_exercise",
            "This is not an exercise folder. Run it in one, or name what to clean: `ter ex clean <id>`, `--course <course>` or `--all`.",
        )
    })
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::{first_line, human_bytes, programs_line};

    #[test]
    fn a_locked_exercise_names_the_first_unfinished_one_before_it() {
        let lesson = |id: &str, title: &str, done: bool, ex: Option<&str>| {
            serde_json::json!({"lesson_id": id, "title": title, "completed": done,
                "exercises": ex.map(|e| vec![serde_json::json!({"exercise_id": e})]).unwrap_or_default()})
        };
        let enrollments: ter_sdk::Enrollments = serde_json::from_value(serde_json::json!({
            "courses": [{"course_id": "c", "title": "C", "lessons": [
                lesson("1", "Blink", true, Some("C-01")),
                lesson("2", "Reading", false, None),
                lesson("3", "Button", false, Some("C-02")),
                lesson("4", "Timer", false, Some("C-03")),
                lesson("5", "Alarm", false, Some("C-04")),
            ]}]
        }))
        .unwrap();
        let generic = "Finish the previous exercise in this course first.";
        assert_eq!(
            first_line(&enrollments, "C-04", generic).unwrap(),
            "The one to finish first is C-02 (\"Button\"): `ter ex fetch C-02`."
        );
        // The site already named it; nothing before it holds it; not listed.
        assert_eq!(first_line(&enrollments, "C-04", "Pass Button first."), None);
        assert_eq!(first_line(&enrollments, "C-02", generic), None);
        assert_eq!(first_line(&enrollments, "X-01", generic), None);
    }

    #[test]
    fn a_program_per_board_says_how_to_build_and_run_them() {
        assert_eq!(programs_line(&[]), None);
        let two = [
            ("A".to_string(), "board_a".to_string()),
            ("B".to_string(), "board_b".to_string()),
        ];
        assert_eq!(
            programs_line(&two).unwrap(),
            "`cargo build` in that folder builds both programs (`board_a` for board A, `board_b` for board B); `ter run` runs each on its board."
        );
    }

    #[test]
    fn bytes_read_like_a_file_manager() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
    }
}

/// Where `ter ex show` found the exercise.
enum Shown {
    /// A fetched folder: read offline, its check.yaml as fetched.
    Folder {
        dir: PathBuf,
        ter: project::TerToml,
        check: Option<(PathBuf, String)>,
    },
    /// Not fetched: one `exercise` call to the site, nothing written.
    Site {
        exercise: Exercise,
        check: Option<String>,
    },
}

#[derive(Serialize)]
struct ShowOut {
    exercise: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    course: Option<String>,
    target: String,
    modes: Vec<String>,
    /// `folder` or `site`.
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    /// The check.yaml read, for a fetched folder: the copy as fetched.
    #[serde(skip_serializing_if = "Option::is_none")]
    check_yaml: Option<PathBuf>,
    has_check: bool,
    /// The check file's requirements, in file order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    requirements: Vec<ShownRequirement>,
    checks: Vec<ShownCheck>,
    /// The modes a run can pass it in: `hardware`, `simulation`, both or
    /// neither.
    passes_in: Vec<&'static str>,
    /// The simulators that can run it: `wokwi`, `sim86`, both or neither.
    sim_venues: Vec<&'static str>,
    summary: String,
}

#[derive(Serialize)]
struct ShownRequirement {
    id: String,
    text: String,
}

#[derive(Serialize)]
struct ShownCheck {
    id: String,
    /// The requirement it tests, when the file has requirements.
    #[serde(skip_serializing_if = "Option::is_none")]
    req: Option<String>,
    kind: &'static str,
    /// Whether a bare board can grade it (serial only, no `setup:`).
    board_grades: bool,
    graded: String,
}

/// `ter ex show [ID_OR_DIR]`: what an exercise checks and which run can
/// pass it. Grades nothing and runs nothing.
pub async fn show(what: Option<String>, json: bool) -> Result<(), CliError> {
    let shown = match what {
        None => from_folder(here_for("show")?)?,
        Some(arg) => {
            let path = PathBuf::from(&arg);
            if let Some(dir) = path
                .is_dir()
                .then(|| project::enclosing_exercise(&path))
                .flatten()
            {
                from_folder(dir)?
            } else if let Some(dir) = fetched_dir(&arg)? {
                from_folder(dir)?
            } else {
                let session = Session::open()?;
                let exercise = session
                    .client
                    .exercise(&arg)
                    .await
                    .map_err(|e| session.forget_dead_token(e.into()))?;
                let check = exercise
                    .files
                    .iter()
                    .find(|f| f.path == crate::run::CHECK_YAML)
                    .map(|f| {
                        f.bytes()
                            .map(|b| String::from_utf8_lossy(&b).into_owned())
                            .map_err(|e| {
                                CliError::new(
                                    "bad_check",
                                    format!("{}'s check.yaml: {e}", exercise.exercise_id),
                                )
                            })
                    })
                    .transpose()?;
                Shown::Site { exercise, check }
            }
        }
    };
    let out = describe(shown)?;
    if json {
        print_json(&out);
    } else {
        print_show(&out);
    }
    Ok(())
}

fn from_folder(dir: PathBuf) -> Result<Shown, CliError> {
    let ter = project::TerToml::load(&dir)?;
    let path = dir.join(crate::run::CHECK_YAML);
    let check = match std::fs::read_to_string(&path) {
        Ok(text) => Some((path, text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(CliError::new(
                "io_error",
                format!("Could not read {}: {e}", path.display()),
            ));
        }
    };
    Ok(Shown::Folder { dir, ter, check })
}

fn describe(shown: Shown) -> Result<ShowOut, CliError> {
    // A simulation run needs the exercise's circuit, whatever its modes say.
    let circuit = match &shown {
        Shown::Folder { dir, .. } => crate::sim::has_circuit(dir),
        Shown::Site { exercise, .. } => exercise
            .files
            .iter()
            .any(|f| f.path == ter_telemetry::wokwi::RUN_DIAGRAM),
    };
    // A sim86 run needs the exercise's sim86 board and pin map.
    let sim86_files = match &shown {
        Shown::Folder { dir, .. } => {
            let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
            read(sim86::BOARD_FILE).zip(read(sim86::PINS_FILE))
        }
        Shown::Site { exercise, .. } => {
            let read = |name: &str| {
                let file = exercise.files.iter().find(|f| f.path == name)?;
                Some(String::from_utf8_lossy(&file.bytes().ok()?).into_owned())
            };
            read(sim86::BOARD_FILE).zip(read(sim86::PINS_FILE))
        }
    };
    let (mut out, text) = match shown {
        Shown::Folder { dir, ter, check } => {
            let (check_yaml, text) = check.unzip();
            (
                ShowOut {
                    exercise: ter.exercise,
                    title: None,
                    course: Some(ter.course),
                    target: ter.target,
                    modes: ter.modes,
                    source: "folder",
                    path: Some(dir),
                    check_yaml,
                    has_check: false,
                    requirements: vec![],
                    checks: vec![],
                    passes_in: vec![],
                    sim_venues: vec![],
                    summary: String::new(),
                },
                text,
            )
        }
        Shown::Site { exercise, check } => (
            ShowOut {
                modes: exercise.modes.clone().unwrap_or_else(default_modes),
                exercise: exercise.exercise_id,
                title: Some(exercise.title).filter(|t| !t.is_empty()),
                course: None,
                target: exercise.target,
                source: "site",
                path: None,
                check_yaml: None,
                has_check: false,
                requirements: vec![],
                checks: vec![],
                passes_in: vec![],
                sim_venues: vec![],
                summary: String::new(),
            },
            check,
        ),
    };
    let hardware = out.modes.iter().any(|m| m == "hardware");
    let sim_mode = out.modes.iter().any(|m| m == "simulation");
    let Some(text) = text else {
        out.summary = "No check: nothing to pass.".into();
        return Ok(out);
    };
    let where_ = out
        .check_yaml
        .clone()
        .unwrap_or_else(|| PathBuf::from(crate::run::CHECK_YAML));
    let file =
        ter_check::CheckFile::parse(&text).map_err(|e| crate::telemetry::bad_check(&where_, e))?;
    // sim86 runs it when its board shows every check: each watched pin on
    // a wired net, each pressed one on a button.
    let on_sim86 = sim86_files
        .as_ref()
        .map(|(board, pins)| crate::sim86::wiring(board, pins, &file).map_err(|e| e.to_string()));
    if sim_mode && circuit {
        out.sim_venues.push("wokwi");
    }
    if sim_mode && matches!(on_sim86, Some(Ok(_))) {
        out.sim_venues.push("sim86");
    }
    let simulation = !out.sim_venues.is_empty();
    out.has_check = true;
    out.requirements = file
        .requirements
        .iter()
        .map(|(id, text)| ShownRequirement {
            id: id.clone(),
            text: text.clone(),
        })
        .collect();
    out.checks = file
        .checks
        .iter()
        .map(|c| {
            let board_grades = file.board_grades(c);
            ShownCheck {
                id: c.id.clone(),
                req: c.req.clone(),
                kind: c.kind_name(),
                board_grades,
                graded: graded_where(board_grades, c.pin().is_some(), hardware, simulation),
            }
        })
        .collect();
    let needs_sim = file.needs_sim();
    if hardware && !needs_sim {
        out.passes_in.push("hardware");
    }
    if simulation {
        out.passes_in.push("simulation");
    }
    out.summary = match (hardware, simulation, needs_sim) {
        (true, true, false) => {
            "Passes on your board (`ter run --hw`) or in simulation (`ter run --sim`).".into()
        }
        (true, false, false) => "Passes on your board: `ter run --hw`.".into(),
        (_, true, true) if hardware => {
            "Passes only in simulation: `ter run --sim`. A run on a board can't complete it.".into()
        }
        (_, true, _) => "Passes in simulation: `ter run --sim`.".into(),
        (false, false, _) => "No ter run can pass it.".into(),
        (_, false, _) => "No ter run can pass it yet: some checks are graded only with a \
                          telemetry board, which ter does not support yet. Mark the lesson \
                          complete on the lesson page once the rest pass."
            .into(),
    };
    if sim_mode && !simulation {
        out.summary.push_str(&format!(
            " Its modes allow simulation, but it has no Wokwi circuit ({}), so `ter run --sim` can't run it.",
            ter_telemetry::wokwi::RUN_DIAGRAM
        ));
    }
    match (sim_mode, &on_sim86) {
        (true, Some(Ok(_))) if circuit => {
            out.summary
                .push_str(" sim86 runs it too: `ter run --sim sim86`.");
        }
        (true, Some(Ok(_))) => {
            out.summary
                .push_str(" The simulator is sim86 (ter sets it up at the first run).");
        }
        (true, Some(Err(why))) => {
            out.summary.push_str(&format!(
                " sim86 does not run it: its sim86 board cannot show these checks ({why})."
            ));
        }
        _ => {}
    }
    Ok(out)
}

/// Where one check is graded, in the exercise's modes, said plainly.
fn graded_where(board_grades: bool, watches_pin: bool, hardware: bool, simulation: bool) -> String {
    match (hardware, simulation) {
        (true, true) if board_grades => "graded on a board and in simulation".into(),
        (true, true) if watches_pin => {
            "graded only in simulation; a board shows it, but ter can't grade it there".into()
        }
        (true, true) => {
            "graded only in simulation: it runs under the setup's input, which only the simulator drives".into()
        }
        (true, false) if board_grades => "graded on a board".into(),
        (true, false) => "graded only with a telemetry board, which ter does not support yet".into(),
        (false, _) => "graded in simulation".into(),
    }
}

fn print_show(out: &ShowOut) {
    match &out.title {
        Some(title) => println!("{title} ({})", out.exercise),
        None => println!("{}", out.exercise),
    }
    if let Some(path) = &out.path {
        println!("  folder  {}", path.display());
    }
    if let Some(course) = &out.course {
        println!("  course  {course}");
    }
    println!("  target  {}", out.target);
    println!("  modes   {}", out.modes.join(", "));
    if out.sim_venues.contains(&"sim86") {
        println!("  sims    {}", out.sim_venues.join(", "));
    }
    if out.has_check {
        match &out.check_yaml {
            Some(path) => println!(
                "  checks  from {} (the copy fetched; the site's can be newer)",
                path.display()
            ),
            None => println!("  checks  from the site (not fetched)"),
        }
        if !out.requirements.is_empty() {
            println!("  requirements");
            let width = out
                .requirements
                .iter()
                .map(|r| r.id.len())
                .max()
                .unwrap_or(0);
            for r in &out.requirements {
                println!("    {:<width$}  {}", r.id, r.text);
            }
        }
        let width = out.checks.iter().map(|c| c.id.len()).max().unwrap_or(0);
        let kind_width = out.checks.iter().map(|c| c.kind.len()).max().unwrap_or(0);
        let req_width = out
            .checks
            .iter()
            .filter_map(|c| c.req.as_ref().map(String::len))
            .max();
        for c in &out.checks {
            match req_width {
                Some(rw) => println!(
                    "    {:<rw$}  {:<width$}  {:<kind_width$}  {}",
                    c.req.as_deref().unwrap_or(""),
                    c.id,
                    c.kind,
                    c.graded
                ),
                None => println!(
                    "    {:<width$}  {:<kind_width$}  {}",
                    c.id, c.kind, c.graded
                ),
            }
        }
    }
    println!("{}", out.summary);
}

fn here_for(command: &str) -> Result<PathBuf, CliError> {
    let cwd = std::env::current_dir()
        .map_err(|e| CliError::new("io_error", format!("No current directory: {e}")))?;
    project::enclosing_exercise(&cwd).ok_or_else(|| {
        CliError::new(
            "not_an_exercise",
            format!(
                "This is not an exercise folder. Run it in one, or name one: `ter ex {command} <id>`."
            ),
        )
    })
}
