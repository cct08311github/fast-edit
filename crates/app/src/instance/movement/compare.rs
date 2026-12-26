//! Compare with immutable saved bytes, never the edited text or a view
//! backed by the live target. A missing version always requires consent.
use super::local;
use crate::app::deliver;
use crate::background;
use crate::files::Stamp;
use crate::tab::{State, Tab, Version};
use fastedit_core::{Snapshot, SMALL_FILE};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const BLOCK: usize = 256 << 10;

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
    let job = background::scan_job(&path.clone(), id, saved.len() > SMALL_FILE, move || {
        let verified = same(&saved, &path, expected, &cancel).unwrap_or(false);
        deliver(id, Version::Content(token), move |a, i| {
            let b = &a.tabs[i].buf;
            if b.comparing {
                let unchanged = b.path.as_ref() == Some(&path) && b.stamp == Some(expected);
                a.compared(i, verified && unchanged);
            }
        });
    });
    if job.is_ok() {
        b.comparing = true;
        b.message = "正在比對移動前後的內容…".into();
    }
}

pub(super) fn same(saved: &Snapshot, path: &Path, expected: Stamp, cancel: &AtomicBool) -> io::Result<bool> {
    if cancel.load(Ordering::Relaxed) || saved.len() != expected.len {
        return Ok(false);
    }
    let mut file = local::open(path, true)?;
    if Stamp::of(&file)? != expected {
        return Ok(false);
    }
    let mut disk = vec![0; BLOCK];
    let mut original = Vec::with_capacity(BLOCK);
    let mut at = 0;
    while at < saved.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let end = (at + BLOCK as u64).min(saved.len());
        let block = &mut disk[..(end - at) as usize];
        saved.read_into(at, end, &mut original)?;
        file.read_exact(block)?;
        if original != block {
            return Ok(false);
        }
        at = end;
    }
    Ok(!cancel.load(Ordering::Relaxed)
        && file.read(&mut disk[..1])? == 0
        && Stamp::of(&file)? == expected
        && Stamp::of(&local::open(path, false)?)? == expected)
}
