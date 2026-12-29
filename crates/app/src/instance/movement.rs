//! A move notification may change a name. It never supplies bytes, opens
//! a document, or grants permission to overwrite the new file.
use super::{listener::Permit, local, move_commit::MoveCommit, redirect::{Match, Redirect}, status, status::Identity};
use crate::app::App;
use crate::background;
use crate::files::{store::Store, Stamp};
use crate::tab::{State, Tab};
use crate::window;
use fast_protocol::{Answer, Code, Moved};
use fastedit_core::{filelist::path_key, session::MAX_BYTES};
use serde_json::Map;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

mod compare;
pub(crate) use compare::same as same_saved;
#[cfg(test)]
mod tests;

pub(super) const WAIT: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Count {
    followed: usize,
    kept: usize,
}

impl Count {
    fn answer(self) -> Answer {
        let mut a = Answer::with(Map::from_iter([("followed".into(), self.followed.into()), ("kept".into(), self.kept.into())]));
        if self.kept != 0 && self.followed == 0 {
            a.code = Code::CHECK_FAILED;
        }
        a
    }
}

struct Row {
    id: u64,
    token: u64,
    name: String,
    // Only the current, idle document may supply an identity for a move.
    stamp: Option<Stamp>,
}

struct Checked {
    row: Row,
    target: Option<Target>,
}

struct Target {
    path: String,
    stamp: Stamp,
    cross: bool,
    changed: bool,
}

fn valid((volume, id): &Identity) -> bool {
    *volume != 0 && *volume != u64::MAX && *id != [0; 16] && *id != [0xff; 16]
}

/// A folder's own identifiers say nothing about the files beneath it.
fn verify(request: &Moved, exact: bool, path: String, old: Stamp, new: Stamp) -> Option<Target> {
    let before = old.identity.filter(valid)?;
    let after = new.identity.filter(valid)?;
    if exact
        && (status::identity(&request.from).is_some_and(|id| id != before)
            || status::identity(&request.to).is_some_and(|id| id != after))
    {
        return None;
    }
    let cross = before.0 != after.0;
    // On another volume even a rounded timestamp leaves the move
    // unverified. Keep the old name instead of accepting a tolerance.
    let changed = (old.len, old.modified) != (new.len, new.modified);
    if (old.encrypted && !new.encrypted) || (cross && changed) || (!cross && before != after) {
        return None;
    }
    Some(Target { path, stamp: new, cross, changed })
}

fn check(request: &Moved, rows: Vec<Row>, until: Instant, pins: &mut Vec<local::Pinned>) -> Option<Vec<Checked>> {
    let mut handles = 16_384usize;
    let redirect = Redirect::new(&request.from.path, &request.to.path);
    let mut remaining = MAX_BYTES;
    let mut checked: Vec<Checked> = Vec::new();
    for row in rows {
        if Instant::now() >= until {
            return None;
        }
        // All names held by a tab are consecutive. A pending operation
        // blocks a move of the whole tab, so count its first match once.
        if checked.last().is_some_and(|c| c.row.id == row.id) {
            continue;
        }
        let (path, exact) = match redirect.target(&row.name) {
            Match::Unrelated => continue,
            Match::InvalidSuffix => {
                checked.push(Checked { row, target: None });
                continue;
            }
            Match::Target(path, exact) => (path, exact),
        };
        let target = row.stamp.filter(|s| s.identity.is_some_and(|id| valid(&id))).and_then(|old| {
            remaining = remaining.checked_sub(path.len())?;
            if handles == 0 {
                return None;
            }
            let pin = local::pin_for_move(Path::new(&path)).ok()?;
            let new = Stamp::of(pin.file()).ok()?;
            let t = verify(request, exact, path, old, new)?;
            handles = handles.checked_sub(pin.count())?;
            pins.push(pin);
            Some(t)
        });
        checked.push(Checked { row, target });
    }
    (Instant::now() < until).then_some(checked)
}

/// Rebuilt at commit time, including pending opens and Save As names.
/// Reserve successful targets as we go. Never assume another tab will
/// also pass its own checks and move out of the way.
#[derive(Default)]
struct Taken {
    names: HashMap<String, u64>,
    ids: HashMap<Identity, u64>,
}

impl Taken {
    fn add(&mut self, owner: u64, path: Option<&str>, stamp: Option<Stamp>) {
        // A name with an unpaired surrogate cannot equal a protocol
        // spelling. Keep its ID, without reserving a different name.
        if let Some(path) = path {
            let name = self.names.entry(path_key(path)).or_insert(owner);
            if *name != owner {
                *name = u64::MAX;
            }
        }
        if let Some(id) = stamp.and_then(|s| s.identity) {
            let current = self.ids.entry(id).or_insert(owner);
            if *current != owner {
                *current = u64::MAX;
            }
        }
    }

    fn reserve(&mut self, row: &Row, t: &Target, dormant: bool) -> bool {
        // An unread, possibly plaintext backup cannot be relabelled as
        // an encrypted one. Doing so could prevent recovery altogether.
        if dormant && t.stamp.encrypted && row.stamp.is_none_or(|s| !s.encrypted) {
            return false;
        }
        let owner = row.id;
        if self.names.get(&path_key(&t.path)).is_some_and(|&id| id != owner)
            || t.stamp.identity.and_then(|id| self.ids.get(&id)).is_some_and(|&id| id != owner)
        {
            return false;
        }
        self.add(owner, Some(&t.path), Some(t.stamp));
        true
    }
}

fn movable(t: &Tab) -> Option<Stamp> {
    let b = &t.buf;
    // An incomplete name can count as kept, never as a move target.
    b.path.as_ref()?.to_str()?;
    if b.writing()
        || b.pending_paths().next().is_some()
        || b.changing.is_some()
        || b.restoring
        || b.comparing
        || b.after.is_some()
        || matches!(b.state, State::Copying | State::Incomplete)
        || (b.state == State::Loading && b.parked.is_none())
    {
        return None;
    }
    b.stamp
}

fn available(a: &App) -> bool {
    !a.quit && !a.journal.starting() && a.round.is_none() && a.modals.is_empty() && !window::dialog_open()
}

fn rows(a: &App) -> Option<Vec<Row>> {
    let mut remaining = MAX_BYTES;
    let mut rows = Vec::new();
    for t in &a.tabs {
        let stamp = movable(t);
        for path in t.buf.held_paths().filter_map(|p| status::known_name(p)) {
            remaining = remaining.checked_sub(path.len())?;
            rows.push(Row { id: t.id, token: t.buf.token, name: path.to_owned(), stamp });
        }
    }
    Some(rows)
}

fn apply(a: &mut App, checked: Vec<Checked>) -> Answer {
    let mut taken = Taken::default();
    let mut index = HashMap::new();
    for (i, tab) in a.tabs.iter().enumerate() {
        index.insert(tab.id, i);
        let b = &tab.buf;
        if let Some(path) = &b.path {
            taken.add(tab.id, path.to_str(), b.stamp);
        }
        for p in b.pending_paths() {
            taken.add(tab.id, p.to_str(), None);
        }
    }

    let mut result = Count::default();
    for Checked { row, target } in checked {
        let Some(&i) = index.get(&row.id) else { continue };
        let t = &mut a.tabs[i];
        let current = movable(t);
        // A pending name may now be the newly saved file. Count the
        // old request without replacing its confirmation with a warning.
        if t.buf.token != row.token
            || (current.is_some() && current != row.stamp)
            || !t.buf.held_paths().any(|p| status::known_name(p) == Some(&row.name))
        {
            result.kept += 1;
            continue;
        }
        let target = target.filter(|new| {
            t.buf.path.as_ref().and_then(|p| p.to_str()) == Some(&row.name)
                && current.is_some()
                && taken.reserve(&row, new, t.buf.dormant_draft())
        });
        let b = &mut t.buf;
        let Some(new) = target else {
            result.kept += 1;
            crate::diagnostics::failure(crate::diagnostics::Stage::FileAction, None);
            b.message = "無法確認移動後的檔案，或檔案正被使用，已保留原路徑".into();
            continue;
        };
        result.followed += 1;
        let path = PathBuf::from(new.path);
        b.path = Some(path.clone());
        b.stamp = Some(new.stamp);
        b.local_only = true;
        // What is on screen stays out of date until reloaded. The watcher
        // starts from the new version, so it cannot say so itself.
        b.stale |= new.changed;
        b.external = b.stale.then_some(crate::watch::CHANGED);
        b.confirm_original |= new.changed;
        b.message = "已更新移動後的路徑".into();
        if b.parked.is_none() {
            // The status bar tracks a missing watcher independently of
            // any message the comparison writes now or on completion.
            crate::watch::watch(t.id, b.token, path.clone(), new.stamp, true);
        }
        if new.cross {
            compare::begin(t, path, new.stamp);
        } else if new.changed {
            b.message = "檔案已移動且內容可能有變動，存檔前需確認".into();
        }
    }
    result.answer()
}

// A slow device cannot hold the pipe or create a succession of stranded
// workers. An expired job is discarded before it can update a tab.
struct Active {
    _permit: Permit,
}
static ACTIVE: AtomicBool = AtomicBool::new(false);

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

const QUEUED: u8 = 0;
const REACHED: u8 = 1;
const APPLYING: u8 = 2;

struct PendingMove {
    rx: mpsc::Receiver<Answer>,
    stage: Arc<AtomicU8>,
    until: Instant,
}

impl PendingMove {
    fn wait(self) -> Answer {
        self.rx.recv_timeout(self.until.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| unanswered(e, self.stage.load(Ordering::SeqCst)))
    }
}

pub(super) fn live(request: Moved, until: Instant) -> Answer {
    queue(request, until).map_or_else(|| Code::BUSY.into(), PendingMove::wait)
}

fn queue(request: Moved, until: Instant) -> Option<PendingMove> {
    let permit = Permit::for_move(&request)?;
    if Instant::now() >= until || ACTIVE.swap(true, Ordering::AcqRel) {
        return None;
    }
    let guard = Arc::new(Active { _permit: permit });
    let (tx, rx) = mpsc::sync_channel(1);
    let stage = Arc::new(AtomicU8::new(QUEUED));
    let theirs = stage.clone();
    window::post(move |a| {
        if Instant::now() >= until || !available(a) {
            return;
        }
        let Some(rows) = rows(a) else { return };
        let _ = background::spawn(move || {
            // Keep names pinned until the UI commits, even if it is
            // delayed. Release the handles off the window thread.
            let active = guard;
            let mut pins = Vec::new();
            let Some(checked) = check(&request, rows, until, &mut pins) else { return };
            let (done, completed) = mpsc::sync_channel(1);
            let pending = MoveCommit::new(until);
            let ui = pending.clone();
            // An abandoned callback still occupies the window queue.
            // Its captured names and single move slot stay charged until
            // the callback has run or the window drops it.
            let slot = active.clone();
            window::post(move |a| {
                theirs.store(REACHED, Ordering::SeqCst);
                let answer = if ui.begin() && available(a) {
                    theirs.store(APPLYING, Ordering::SeqCst);
                    apply(a, checked)
                } else {
                    Code::BUSY.into()
                };
                drop(slot);
                let _ = done.send(answer);
            });
            let answer = pending.wait(completed);
            drop(pins);
            drop(active);
            if let Some(answer) = answer {
                let _ = tx.send(answer);
            }
        });
    });
    Some(PendingMove { rx, stage, until })
}

/// A dropped callback before applying changed nothing. Once application
/// begins, even losing the channel cannot prove the tabs are unchanged.
fn unanswered(why: mpsc::RecvTimeoutError, stage: u8) -> Answer {
    match (why, stage) {
        (_, QUEUED) | (mpsc::RecvTimeoutError::Disconnected, REACHED) => Code::BUSY.into(),
        _ => Code::NO_ANSWER.into(),
    }
}

pub(super) fn cold(request: Moved, until: Instant, serving: &AtomicBool) -> Answer {
    if Instant::now() >= until || serving.load(Ordering::SeqCst) {
        return Code::BUSY.into();
    }
    match Store::existing() {
        _ if Instant::now() >= until => Code::BUSY.into(),
        Ok(mut store) => on_disk_until(&mut store, &request, until, serving),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Count::default().answer(),
        Err(_) => Code::BUSY.into(),
    }
}

#[cfg(test)]
fn on_disk(store: &mut Store, request: &Moved) -> Answer {
    on_disk_until(
        store,
        request,
        Instant::now() + WAIT,
        &AtomicBool::default(),
    )
}

fn on_disk_until(
    store: &mut Store,
    request: &Moved,
    until: Instant,
    serving: &AtomicBool,
) -> Answer {
    if Instant::now() >= until || serving.load(Ordering::SeqCst) {
        return Code::BUSY.into();
    }
    let loaded = store.load();
    if !loaded.warning.is_empty() {
        return Code::CHECK_FAILED.into();
    }
    let mut session = loaded.session;
    let mut taken = Taken::default();
    let mut rows = vec![];
    for (index, entry) in session.tabs.iter().enumerate() {
        let Some(name) = &entry.path else { continue };
        let stamp = entry.stamp.map(Into::into);
        taken.add(index as u64, Some(name), stamp);
        rows.push(Row { id: index as u64, token: 0, name: name.clone(), stamp });
    }
    let mut pins = Vec::new();
    let Some(checked) = check(request, rows, until, &mut pins) else { return Code::BUSY.into() };
    let mut count = Count::default();
    for Checked { row, target } in checked {
        let entry = &mut session.tabs[row.id as usize];
        let Some(t) = target.filter(|t| taken.reserve(&row, t, entry.backup.is_some())) else {
            count.kept += 1;
            continue;
        };
        entry.path = Some(t.path);
        entry.stamp = Some(t.stamp.into());
        entry.local_only = true;
        entry.confirm_original |= t.cross || t.changed;
        if entry.backup.is_none() {
            entry.top = entry.top.min(t.stamp.len);
            entry.caret = entry.caret.min(t.stamp.len);
            entry.anchor = entry.anchor.min(t.stamp.len);
        }
        count.followed += 1;
    }
    if Instant::now() >= until || serving.load(Ordering::SeqCst) {
        return Code::BUSY.into();
    }
    if count.followed > 0 {
        let dormant = session.tabs.iter().filter_map(|entry| entry.backup).collect();
        // Writing the staged file and checking dormant backups can be
        // slow. Race settle() immediately before the first rename.
        let mut withdrawn = false;
        let result = store.write_if(&session, &dormant, || {
            if serving.swap(true, Ordering::SeqCst) || Instant::now() >= until {
                withdrawn = true;
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            Ok(())
        });
        if withdrawn {
            return Code::BUSY.into();
        }
        if result.is_err() {
            if store.unsure() {
                return Code::NO_ANSWER.into();
            }
            count.kept += count.followed;
            count.followed = 0;
        }
    }
    count.answer()
}
