//! What was sent and received, kept across restarts (`activity.json`, the same fields as on Android): which files
//! made it, and why the others didn't. What a text or link said is never written down.
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use gtk::glib;
use serde::{Deserialize, Serialize};

use super::transfer::{End, State, Transfer};

const KEEP: usize = 200;
const KEEP_FILES: usize = 500;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PastFile {
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(rename = "s")]
    pub size: u64,
    #[serde(rename = "e")]
    pub end: End,
}

/// One finished share, as Activity shows it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Past {
    /// Milliseconds since 1970.
    pub at: i64,
    pub peer: String,
    #[serde(rename = "in")]
    pub incoming: bool,
    pub title: String,
    pub outcome: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How many files there were (the list is cut short for huge folders).
    pub count: usize,
    pub arrived: usize,
    pub missing: usize,
    pub size: u64,
    pub files: Vec<PastFile>,
    /// Received: the file (the last of several), or the folder they came in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
    /// `saved` is all of it: one file, or one folder.
    #[serde(default)]
    pub whole: bool,
}

impl Past {
    pub fn of(t: &Transfer, error: Option<String>) -> Past {
        let ends: Vec<End> = (0..t.files.len()).map(|i| t.end(i)).collect();
        // what didn't arrive goes first in line, so it's there even when a huge folder is cut short
        let mut order: Vec<usize> = (0..ends.len()).collect();
        order.sort_by_key(|i| ends[*i] != End::Missing);
        order.truncate(KEEP_FILES);
        order.sort();
        let count = |e| ends.iter().filter(|x| **x == e).count();
        Past {
            at: glib::real_time() / 1000,
            peer: t.peer.clone(),
            incoming: t.incoming,
            title: t.title(),
            outcome: t.state,
            error,
            count: ends.len(),
            arrived: count(End::Arrived),
            missing: count(End::Missing),
            size: t.size(),
            files: order.into_iter().map(|i| PastFile { name: t.files[i].name.clone(), folder: t.files[i].folder.clone(), size: t.files[i].size, end: ends[i] }).collect(),
            saved: t.saved.as_ref().filter(|_| t.incoming).map(|p| p.to_string_lossy().into_owned()),
            whole: t.files.len() == 1 || t.folder().is_some(),
        }
    }

    /// In the list.
    pub fn status(&self) -> String {
        match self.outcome {
            State::Done if self.incoming => "SAVED".into(),
            State::Done => "SENT".into(),
            _ if self.count > 1 && self.missing < self.count => format!("{} OF {}", self.count - self.missing, self.count),
            _ => self.outcome().to_uppercase(),
        }
    }

    pub fn outcome(&self) -> &'static str {
        match self.outcome {
            State::Done => if self.incoming { "Received" } else { "Sent" },
            State::Declined => "Declined",
            State::Cancelled => "Cancelled",
            _ => "Failed",
        }
    }

    /// "3 of 5 files arrived", when not all of them did.
    pub fn tally(&self) -> Option<String> {
        if self.outcome == State::Done || self.count < 2 {
            return None;
        }
        Some(if self.arrived + self.missing == self.count {
            format!("{} of {} files arrived", self.arrived, self.count)
        } else {
            format!("{} of {} files sent{}", self.count - self.missing, self.count, if self.arrived == 0 { ", not confirmed" } else { "" })
        })
    }

    /// "31 Dec, 15:44", the clock as this system's language writes it.
    pub fn when(&self) -> String {
        let Ok(t) = glib::DateTime::from_unix_local(self.at / 1000) else { return String::new() };
        let this_year = glib::DateTime::now_local().is_ok_and(|n| n.year() == t.year());
        let get = |f: &str| t.format(f).map(|s| s.to_string()).unwrap_or_default();
        let half = get("%p");
        let clock = if !half.is_empty() && get("%X").contains(&half) { "%-I:%M %p" } else { "%H:%M" };
        get(&format!("%-d %b{}, {clock}", if this_year { "" } else { " %Y" }))
    }
}

pub struct History {
    /// Newest first.
    pub shares: Vec<Arc<Past>>,
    /// Written by one thread, in order: a long list must not hold up the window.
    disk: Option<(mpsc::Sender<Vec<Arc<Past>>>, JoinHandle<()>)>,
}

impl History {
    pub fn load(dir: &Path) -> History {
        let file = dir.join("activity.json");
        // one entry that can't be read doesn't take the others with it
        let all: Vec<serde_json::Value> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let shares = all.into_iter().filter_map(|v| serde_json::from_value(v).ok()).map(Arc::new).take(KEEP).collect();
        let (tx, rx) = mpsc::channel::<Vec<Arc<Past>>>();
        let thread = std::thread::spawn(move || {
            while let Ok(mut all) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    all = newer;
                }
                if let Err(e) = write(&file, &all) {
                    eprintln!("drift: {}: {e}", file.display());
                }
            }
        });
        History { shares, disk: Some((tx, thread)) }
    }

    pub fn add(&mut self, p: Past) {
        self.shares.insert(0, Arc::new(p));
        self.shares.truncate(KEEP);
        self.save();
    }

    pub fn clear(&mut self) {
        self.shares.clear();
        self.save();
    }

    fn save(&self) {
        if let Some((tx, _)) = &self.disk {
            let _ = tx.send(self.shares.clone());
        }
    }

    /// Waits until everything is on disk; nothing is written after it.
    pub fn close(&mut self) {
        if let Some((tx, thread)) = self.disk.take() {
            drop(tx);
            let _ = thread.join();
        }
    }
}

fn write(file: &PathBuf, all: &[Arc<Past>]) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let all: Vec<&Past> = all.iter().map(|p| &**p).collect();
    // aside first, so a crash can't leave half a file; only this user can read it
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(&serde_json::to_vec(&all)?)?;
    std::fs::rename(tmp, file)
}

#[cfg(test)]
mod tests {
    use super::super::core::FileInfo;
    use super::*;

    fn share(n: usize, state: State) -> Transfer {
        let files = (0..n).map(|i| FileInfo { name: format!("{i}.jpg"), size: 10, folder: None }).collect();
        Transfer { peer: "Phone".into(), incoming: true, files, state, ..Default::default() }
    }

    #[test]
    fn it_survives_a_restart_and_a_broken_entry() {
        let dir = std::env::temp_dir().join(format!("drift-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = History::load(&dir);
        let mut t = share(1, State::Done);
        t.saved = Some("/x/0.jpg".into());
        (t.texts, t.text) = (1, Some("a secret".into()));
        h.add(Past::of(&t, None));
        h.add(Past::of(&share(2, State::Failed), Some("The transfer stopped".into())));
        h.close();
        let raw = std::fs::read_to_string(dir.join("activity.json")).unwrap();
        assert!(!raw.contains("a secret"));
        let back = History::load(&dir);
        assert_eq!(back.shares, h.shares);
        assert_eq!((back.shares[0].status().as_str(), back.shares[1].status().as_str()), ("FAILED", "SAVED"));
        std::fs::write(dir.join("activity.json"), raw.replacen("Failed", "Exploded", 1)).unwrap();
        assert_eq!(History::load(&dir).shares.len(), 1);
        let mut h = History::load(&dir);
        h.clear();
        h.close();
        assert!(History::load(&dir).shares.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn some_arrived() {
        let mut t = share(5, State::Failed);
        (0..3).for_each(|i| t.mark(i, true));
        let p = Past::of(&t, None);
        assert_eq!((p.status().as_str(), p.tally().as_deref()), ("3 OF 5", Some("3 of 5 files arrived")));
        assert_eq!(p.files[4].end, End::Missing);
        // stock Quick Share confirms nothing
        let mut t = share(3, State::Failed);
        t.mark(0, false);
        assert_eq!(Past::of(&t, None).tally().as_deref(), Some("1 of 3 files sent, not confirmed"));
        // a Drift device does, so "sent" alone isn't enough there
        t.mark(1, true);
        assert_eq!((t.end(0), t.end(1), t.end(2)), (End::Missing, End::Arrived, End::Missing));
        assert_eq!(Past::of(&share(3, State::Declined), None).status(), "DECLINED");
    }

    #[test]
    fn huge_folders_keep_what_is_missing() {
        let mut t = share(2000, State::Failed);
        (0..1999).for_each(|i| t.mark(i, true));
        let p = Past::of(&t, None);
        assert_eq!((p.files.len(), p.count, p.missing), (KEEP_FILES, 2000, 1));
        assert_eq!(p.files.last().unwrap().name, "1999.jpg");
    }
}
