//! A live run's full record of its lines: every change of level of every
//! line shown, kept on disk for as long as the run is, so the page can
//! draw a fast line edge by edge once it is zoomed in far enough, while
//! the model itself sends only its summaries.
//!
//! One file per line, one record per change: 8 bytes, little endian, the
//! board time in ns shifted left by one and the level in the low bit. The
//! records are in board time order (a change heard late is kept at the
//! time of the one before it), so a time window is found by a binary
//! search of the file, with no index of its own. A change is written as
//! the shown clock passes it, so the record never holds the future of
//! what the page shows. A line keeps at most `cap` changes; past them,
//! and past a failed write, it keeps nothing more and says from when.
//!
//! The record is the epoch's: a reset starts a new one, and the folder
//! goes when the record is dropped.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

/// The most changes kept per line: 400 MB, a 20 kHz line for 20 minutes.
pub const KEPT_PER_LINE: u64 = 50_000_000;
/// The most changes one window answers with.
pub const WINDOW_MAX: u64 = 20_000;

const RECORD: u64 = 8;

struct Kept {
    path: PathBuf,
    out: Option<BufWriter<File>>,
    /// The changes written.
    n: u64,
    last_ns: u64,
    /// The board time from which nothing more is kept, once the cap is
    /// reached or a write failed.
    stopped_at: Option<f64>,
}

/// The record of one epoch's lines.
pub struct Record {
    dir: PathBuf,
    lines: BTreeMap<String, Kept>,
    cap: u64,
}

/// One line's record as it stood when a window was asked for: read from
/// it without holding the model.
#[derive(Debug, Clone)]
pub struct LineRecord {
    pub path: PathBuf,
    pub n: u64,
    pub stopped_at: Option<f64>,
}

/// What a window of a line's record holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Window {
    /// The level at the window's start (`None` before the first change),
    /// and each change in it, `(ms, level)`.
    Edges {
        level: Option<u8>,
        edges: Vec<(f64, u8)>,
    },
    /// More changes than one answer holds.
    TooMany { count: u64 },
}

impl Record {
    /// A record of `lines` in folder `dir`, made as the first change is
    /// written, keeping at most `cap` changes a line.
    pub fn new(dir: PathBuf, lines: impl IntoIterator<Item = String>, cap: u64) -> Self {
        let lines = lines
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let kept = Kept {
                    path: dir.join(format!("{i}.edges")),
                    out: None,
                    n: 0,
                    last_ns: 0,
                    stopped_at: None,
                };
                (name, kept)
            })
            .collect();
        Self { dir, lines, cap }
    }

    /// Line `name` changed to `level` at board time `t` ms.
    pub fn edge(&mut self, name: &str, t: f64, level: u8) {
        let cap = self.cap;
        let dir = self.dir.clone();
        let Some(kept) = self.lines.get_mut(name) else {
            return;
        };
        if kept.stopped_at.is_some() {
            return;
        }
        if kept.n >= cap {
            kept.stopped_at = Some(t);
            kept.out = None;
            return;
        }
        if kept.out.is_none() {
            let opened = std::fs::create_dir_all(&dir).and_then(|()| File::create(&kept.path));
            match opened {
                Ok(file) => kept.out = Some(BufWriter::with_capacity(64 * 1024, file)),
                Err(_) => {
                    kept.stopped_at = Some(t);
                    return;
                }
            }
        }
        let ns = ((t.max(0.0) * 1e6).round() as u64).max(kept.last_ns);
        let word = (ns << 1) | u64::from(level & 1);
        let written = kept
            .out
            .as_mut()
            .is_some_and(|out| out.write_all(&word.to_le_bytes()).is_ok());
        if written {
            kept.n += 1;
            kept.last_ns = ns;
        } else {
            kept.stopped_at = Some(t);
            kept.out = None;
        }
    }

    /// Line `name`'s record as it is now, written out to its file.
    pub fn line(&mut self, name: &str) -> Option<LineRecord> {
        let kept = self.lines.get_mut(name)?;
        if let Some(out) = kept.out.as_mut()
            && out.flush().is_err()
        {
            // What did not reach the file is not kept.
            kept.out = None;
            kept.stopped_at = Some(kept.last_ns as f64 / 1e6);
            kept.n = std::fs::metadata(&kept.path).map_or(0, |m| m.len() / RECORD);
        }
        Some(LineRecord {
            path: kept.path.clone(),
            n: kept.n,
            stopped_at: kept.stopped_at,
        })
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        for kept in self.lines.values_mut() {
            kept.out = None;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl LineRecord {
    /// The changes after `from_ms` up to `to_ms`, and the level at
    /// `from_ms`; more than `max` of them is [`Window::TooMany`].
    pub fn window(&self, from_ms: f64, to_ms: f64, max: u64) -> std::io::Result<Window> {
        if self.n == 0 {
            return Ok(Window::Edges {
                level: None,
                edges: Vec::new(),
            });
        }
        let mut file = File::open(&self.path)?;
        let from_ns = (from_ms.max(0.0) * 1e6).round() as u64;
        let to_ns = (to_ms.max(0.0) * 1e6).round() as u64;
        // The first record after `from`, and the first after `to`.
        let lo = first_after(&mut file, self.n, from_ns)?;
        let hi = first_after(&mut file, self.n, to_ns.max(from_ns))?;
        let count = hi - lo;
        if count > max {
            return Ok(Window::TooMany { count });
        }
        let level = if lo > 0 {
            Some((read_at(&mut file, lo - 1)? & 1) as u8)
        } else {
            None
        };
        let mut bytes = vec![0u8; (count * RECORD) as usize];
        file.seek(SeekFrom::Start(lo * RECORD))?;
        file.read_exact(&mut bytes)?;
        let (words, _) = bytes.as_chunks::<{ RECORD as usize }>();
        let edges = words
            .iter()
            .map(|c| {
                let word = u64::from_le_bytes(*c);
                ((word >> 1) as f64 / 1e6, (word & 1) as u8)
            })
            .collect();
        Ok(Window::Edges { level, edges })
    }
}

fn read_at(file: &mut File, i: u64) -> std::io::Result<u64> {
    let mut word = [0u8; RECORD as usize];
    file.seek(SeekFrom::Start(i * RECORD))?;
    file.read_exact(&mut word)?;
    Ok(u64::from_le_bytes(word))
}

/// The index of the first of the `n` records later than `ns`, or `n`.
fn first_after(file: &mut File, n: u64, ns: u64) -> std::io::Result<u64> {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if read_at(file, mid)? >> 1 <= ns {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(dir: &std::path::Path, cap: u64) -> Record {
        Record::new(dir.join("e1"), ["led".to_string(), "pwm".to_string()], cap)
    }

    #[test]
    fn a_window_has_the_level_at_its_start_and_the_changes_in_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = record(tmp.path(), 100);
        for i in 0..10 {
            r.edge("pwm", 1.0 + f64::from(i) * 0.25, u8::from(i % 2 == 0));
        }
        let pwm = r.line("pwm").unwrap();
        assert_eq!(pwm.n, 10);
        // 1.0 high, 1.25 low, 1.5 high, 1.75 low, 2.0 high, ...
        assert_eq!(
            pwm.window(1.3, 2.0, 100).unwrap(),
            Window::Edges {
                level: Some(0),
                edges: vec![(1.5, 1), (1.75, 0), (2.0, 1)],
            }
        );
        // Before the first change the level is not known.
        assert_eq!(
            pwm.window(0.0, 1.1, 100).unwrap(),
            Window::Edges {
                level: None,
                edges: vec![(1.0, 1)],
            }
        );
        // A change at the window's start is its level, not a change in it.
        assert_eq!(
            pwm.window(1.25, 1.3, 100).unwrap(),
            Window::Edges {
                level: Some(0),
                edges: vec![],
            }
        );
        // Past the last change: its level, nothing more.
        assert_eq!(
            pwm.window(9.0, 10.0, 100).unwrap(),
            Window::Edges {
                level: Some(0),
                edges: vec![],
            }
        );
        // A line with no change has nothing, and no file.
        assert_eq!(
            r.line("led").unwrap().window(0.0, 10.0, 100).unwrap(),
            Window::Edges {
                level: None,
                edges: vec![],
            }
        );
        assert!(r.line("nope").is_none());
    }

    #[test]
    fn a_window_with_more_changes_than_an_answer_holds_says_how_many() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = record(tmp.path(), 1_000);
        for i in 0..500 {
            r.edge("pwm", f64::from(i) * 0.01, (i % 2) as u8);
        }
        let pwm = r.line("pwm").unwrap();
        assert_eq!(
            pwm.window(0.5, 4.0, 100).unwrap(),
            Window::TooMany { count: 350 }
        );
        match pwm.window(0.5, 1.5, 100).unwrap() {
            Window::Edges { level, edges } => {
                assert_eq!(level, Some(0));
                assert_eq!(edges.len(), 100);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn times_keep_to_the_ns_and_a_late_change_keeps_the_order() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = record(tmp.path(), 100);
        r.edge("pwm", 0.000_001, 1);
        r.edge("pwm", 2.5, 0);
        r.edge("pwm", 2.0, 1);
        let Window::Edges { edges, .. } = r.line("pwm").unwrap().window(0.0, 5.0, 100).unwrap()
        else {
            panic!()
        };
        assert_eq!(edges, vec![(0.000_001, 1), (2.5, 0), (2.5, 1)]);
    }

    #[test]
    fn a_line_past_its_cap_keeps_nothing_more_and_says_from_when() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = record(tmp.path(), 4);
        for i in 0..10 {
            r.edge("pwm", f64::from(i), (i % 2) as u8);
        }
        let pwm = r.line("pwm").unwrap();
        assert_eq!((pwm.n, pwm.stopped_at), (4, Some(4.0)));
        assert_eq!(
            std::fs::metadata(&pwm.path).unwrap().len(),
            4 * RECORD,
            "nothing past the cap is written"
        );
        // The other line keeps on.
        r.edge("led", 7.0, 1);
        assert_eq!(r.line("led").unwrap().stopped_at, None);
    }

    #[test]
    fn the_folder_goes_with_the_record() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = record(tmp.path(), 4);
        r.edge("pwm", 1.0, 1);
        let path = r.line("pwm").unwrap().path;
        assert!(path.exists());
        drop(r);
        assert!(!tmp.path().join("e1").exists());
    }
}
