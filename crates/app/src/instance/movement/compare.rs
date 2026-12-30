//! Compare with immutable saved bytes, never the edited text or a view
//! backed by the live target. A missing version always requires consent.
use super::local;
use crate::app::deliver;
use crate::background;
use crate::files::Stamp;
use crate::tab::{State, Tab, Version};
use fastedit_core::{Snapshot, SMALL_FILE};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) fn begin(t: &mut Tab, path: PathBuf, expected: Stamp) {
    let b = &mut t.buf;
    let already = b.confirm_original;
    b.confirm_original = true;
    b.message = "無法確認移動前後內容相同，存檔前需確認".into();
    if already || b.parked.is_some() || b.state != State::Ready {
        return;
    }
    let Some(saved) = b.doc.saved_snapshot().filter(|s| s.len() == expected.len).cloned() else { return };
    let (id, token, cancel) = (t.id, b.token, b.cancel.clone());
    let op = b.next_op();
    let job = background::scan_job(&path.clone(), id, saved.len() > SMALL_FILE, move || {
        let verified = same(&saved, &path, expected, &cancel, None).unwrap_or_else(|e| {
            if !cancel.load(Ordering::Relaxed) {
                crate::diagnostics::failure(crate::diagnostics::Stage::FileAction, e.raw_os_error());
            }
            false
        });
        deliver(id, Version::Content(token), move |a, i| {
            let b = &mut a.tabs[i].buf;
            if b.settle_check(op) {
                let unchanged = b.path.as_ref() == Some(&path) && b.stamp == Some(expected);
                a.compared(i, verified && unchanged);
            }
        });
    });
    match job {
        Ok(()) => {
            b.begin_comparison(op);
            b.message = "正在比對移動前後的內容…".into();
        }
        Err(e) => crate::diagnostics::failure(crate::diagnostics::Stage::FileAction, e.raw_os_error()),
    }
}

pub(crate) fn same(saved: &Snapshot, path: &Path, expected: Stamp, cancel: &AtomicBool, until: Option<Instant>) -> io::Result<bool> {
    if cancel.load(Ordering::Relaxed) || saved.len() != expected.len {
        return Ok(false);
    }
    let file = local::open(path, true)?;
    Ok(crate::files::matches_snapshot(&file, expected, saved, Some(cancel), until)?
        && Stamp::of(&local::open(path, false)?)? == expected)
}
