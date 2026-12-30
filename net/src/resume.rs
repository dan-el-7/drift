//! Shares whose link died, kept for a while so the sender can carry on where it stopped (see
//! `drift_core::resume` for who may). In memory only: closing Drift ends them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use drift_core::resume::{self, Have, Secret, ShareId};
use drift_core::sharing::IncomingFile;
use drift_core::trust::PeerKey;
use tokio::sync::Notify;

/// How long the receiver keeps an unfinished share, and a finished one (its last "saved" may be lost).
pub const KEEP: Duration = Duration::from_secs(90);
/// How long the sender keeps trying. Shorter, so it never comes back to a share that was given up.
pub const RETRY: Duration = Duration::from_secs(75);

/// One announced file, as far as it got.
#[derive(Clone, Debug, PartialEq)]
pub enum Kept {
    Nothing,
    Part { part: PathBuf, dest: PathBuf, bytes: u64 },
    Saved,
}

pub struct Interrupted {
    /// The app's number for the share: it stays the same one on screen.
    pub share: u64,
    pub secret: Secret,
    pub peer: Option<PeerKey>,
    /// As announced: name, size, folder.
    pub files: Vec<(String, i64, Option<String>)>,
    pub kept: Vec<Kept>,
    /// Folders already made for it.
    pub tops: HashMap<String, String>,
    /// The user cancelled it meanwhile: its sender is turned away.
    pub given_up: bool,
}

static STORE: Mutex<Option<HashMap<ShareId, (Instant, Interrupted)>>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut HashMap<ShareId, (Instant, Interrupted)>) -> T) -> T {
    f(STORE.lock().unwrap().get_or_insert_default())
}

impl Interrupted {
    pub fn describe(files: &[IncomingFile]) -> Vec<(String, i64, Option<String>)> {
        files.iter().map(|f| (f.name.clone(), f.size, f.parent.clone())).collect()
    }

    fn discard(&mut self) {
        for k in self.kept.drain(..) {
            if let Kept::Part { part, .. } = k {
                let _ = std::fs::remove_file(part);
            }
        }
    }

    /// What we tell the sender. A part that's no longer there in full counts as nothing.
    pub fn have(&mut self) -> Vec<Have> {
        self.kept
            .iter_mut()
            .map(|k| match k {
                Kept::Saved => Have::Saved,
                Kept::Part { part, bytes, .. } if std::fs::metadata(&*part).is_ok_and(|m| m.len() >= *bytes) => Have::Bytes(*bytes),
                _ => {
                    *k = Kept::Nothing;
                    Have::Bytes(0)
                }
            })
            .collect()
    }
}

/// Shares being received, and how to stop each. A sender often notices a dead link first, and is back
/// while we still think the old connection is fine.
static RUNNING: Mutex<Vec<(ShareId, Secret, Arc<Notify>)>> = Mutex::new(Vec::new());

/// This share is running; the returned signal says to end it, its sender is back on another connection.
pub fn running(id: ShareId, secret: Secret) -> Arc<Notify> {
    let stop = Arc::new(Notify::new());
    RUNNING.lock().unwrap().push((id, secret, stop.clone()));
    stop
}

pub fn ended(stop: &Arc<Notify>) {
    RUNNING.lock().unwrap().retain(|r| !Arc::ptr_eq(&r.2, stop));
}

/// If this share still runs on an old connection, end that and wait until it's kept.
pub async fn take_over(id: &ShareId, auth: &[u8; 32], proof: &[u8]) {
    let stop = RUNNING.lock().unwrap().iter().find(|r| r.0 == *id && resume::verify(&r.1, resume::SENDER, id, auth, proof)).map(|r| r.2.clone());
    let Some(stop) = stop else { return };
    tracing::info!("the sender is back before the old link was given up; moving the share over");
    stop.notify_one();
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if !RUNNING.lock().unwrap().iter().any(|r| Arc::ptr_eq(&r.2, &stop)) {
            return;
        }
    }
}

/// Keep a share for its sender to come back to; its partial files go when the time is up.
pub fn keep(id: ShareId, i: Interrupted) {
    let at = Instant::now();
    if let Some((_, mut old)) = with(|m| m.insert(id, (at, i))) {
        old.discard();
    }
    tokio::spawn(async move {
        tokio::time::sleep(KEEP).await;
        let gone = with(|m| if m.get(&id).is_some_and(|(t, _)| *t == at) { m.remove(&id) } else { None });
        if let Some((_, mut i)) = gone {
            let _ = tokio::task::spawn_blocking(move || i.discard()).await;
        }
    });
}

/// The sender is back: hand over what we kept, if it proves it's the same one with the same files.
pub fn take(id: &ShareId, auth: &[u8; 32], proof: &[u8], peer: Option<&PeerKey>, files: &[IncomingFile]) -> Option<Interrupted> {
    with(|m| {
        let (_, i) = m.get(id)?;
        let ok = resume::verify(&i.secret, resume::SENDER, id, auth, proof) && i.peer.as_ref() == peer && i.files == Interrupted::describe(files);
        if !ok {
            tracing::warn!("a share that claims to continue an earlier one doesn't match it");
            return None;
        }
        m.remove(id).map(|(_, i)| i)
    })
}

/// The user doesn't want this share any more: its parts go, and its sender is turned away.
pub fn forget(share: u64) {
    with(|m| {
        for (_, i) in m.values_mut().filter(|(_, i)| i.share == share) {
            i.discard();
            i.given_up = true;
        }
    });
}

/// The sender's side of a share, kept from one connection to the next.
#[derive(Debug, Default)]
pub struct Sending(Mutex<Sent>);

#[derive(Debug, Default)]
struct Sent {
    id: Option<ShareId>,
    secret: Option<Secret>,
    /// Size and time of every file when the share began: a file that changed since can't be continued.
    stamps: Vec<(u64, Option<SystemTime>)>,
    /// The receiver said it can continue shares.
    supported: bool,
}

impl Sending {
    /// A new connection for this share. Returns its id, and the secret if there's something to continue.
    pub(crate) fn begin(&self, stamps: Vec<(u64, Option<SystemTime>)>) -> (ShareId, Option<Secret>) {
        let mut s = self.0.lock().unwrap();
        if s.id.is_none() || s.stamps != stamps {
            *s = Sent { id: Some(resume::new_id()), secret: None, stamps, supported: false };
        }
        (s.id.unwrap(), s.secret)
    }

    /// The share runs on this connection. The first one's secret stays (the receiver keeps it too).
    pub(crate) fn accepted(&self, secret: Secret, supported: bool) {
        let mut s = self.0.lock().unwrap();
        s.supported = supported;
        s.secret = Some(secret);
    }

    pub fn can_resume(&self) -> bool {
        self.0.lock().unwrap().supported
    }
}
