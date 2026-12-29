//! Turn one dormant entry into a view. A failed read leaves the tab in
//! place. Any pending typing is retained separately rather than applied to
//! different bytes.
use crate::app::{deliver_sources, repaint_later, App};
use crate::background;
use crate::files::{self, Opened, Scan, Stamp};
use crate::memory::fingerprint;
use crate::tab::Version;
use fastedit_core::{Access, Document, Enc, Snapshot, SMALL_FILE};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

struct Restored {
    file: Opened,
    scan: Option<Scan>,
    digest: Option<[u8; 32]>,
    start: u64,
    crlf: bool,
    position: (u64, u64, u64),
}

/// Never insert in the middle of a multibyte character, a CRLF or a BOM.
/// Read only the surrounding display row, even near the end of a huge file.
pub(crate) fn position(s: &Snapshot, start: u64, (top, caret, anchor): (u64, u64, u64)) -> Option<(u64, u64, u64)> {
    let at = |n: u64| {
        let n = n.clamp(start.min(s.len()), s.len());
        if n == start || n == s.len() {
            return Some(n);
        }
        let row = s.row_start(n, Access::Block)?;
        let from = row.max(start).min(n);
        let b = s.read(from, (n + 4).min(s.len()), Access::Block)?;
        let mut i = s.enc.snap(&b, (n - from) as usize);
        let u = s.enc.unit();
        if i >= u && i + u <= b.len() && s.enc.decode(&b[i - u..i + u]).text == [13, 10] {
            i -= u;
        }
        Some(from + i as u64)
    };
    let top = s.row_start(top.min(s.len()), Access::Block)?;
    let c = at(caret)?;
    Some((top, c, if anchor == caret { c } else { at(anchor)? }))
}

fn read(
    mut o: Opened,
    stamp: Option<Stamp>,
    expected: Option<[u8; 32]>,
    enc: Option<Enc>,
    place: (u64, u64, u64),
    cancel: &AtomicBool,
) -> io::Result<Restored> {
    if stamp.is_some_and(|was| o.stamp != was) {
        return Err(io::Error::other("檔案與工作階段記錄的版本不同"));
    }
    if let Some(enc) = enc {
        o.enc = enc;
        o.guess = false;
    }
    // A large file must show its first screen without waiting for indexing.
    let scan = if o.stamp.len <= SMALL_FILE {
        let scan = files::scan(&o, cancel, &|_| {});
        match scan {
            Scan::Failed => return Err(io::Error::other("檔案讀取不完整")),
            Scan::Done { enc, .. } => o.enc = enc,
        }
        Some(scan)
    } else {
        None
    };
    let digest = fingerprint(&o.source);
    if expected.is_some() && expected != digest {
        return Err(io::Error::other("檔案內容與上次關閉時不同或無法核對"));
    }
    let snap = Snapshot::from_source(o.source.clone(), o.enc);
    let (start, crlf) = files::header(&snap, Access::Block).ok_or(io::ErrorKind::UnexpectedEof)?;
    let position = position(&snap, start, place).ok_or(io::ErrorKind::UnexpectedEof)?;
    if Stamp::probe(&o.path, o.local_only)? != o.stamp {
        return Err(io::Error::other("檔案在讀取時變動"));
    }
    Ok(Restored { file: o, scan, digest, start, crlf, position })
}

impl App {
    pub(crate) fn resume_session_entry(&mut self, enc: Option<Enc>) {
        let t = self.tab_mut();
        let b = &mut t.buf;
        let (Some(path), None) = (b.path.clone(), &b.wanted) else { return };
        let tab = t.id;
        let place = (t.view.top, t.view.caret, t.view.anchor);
        let (stamp, digest, cancel) = (b.stamp, b.digest, b.cancel.clone());
        b.opening += 1;
        b.wanted = Some(path.clone());
        b.reloading = false;
        b.message = "正在還原頁籤…".into();
        let of = Version::Opening(b.opening);
        let large = stamp.is_some_and(|s| s.len > SMALL_FILE);
        let local_only = b.local_only;
        let started = background::scan_job(&path.clone(), tab, large, move || {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let result = files::open_scoped(&path, repaint_later(), local_only)
                .and_then(|o| read(o, stamp, digest, enc, place, &cancel));
            let sources = background::Sources::one(result.as_ref().ok().map(|r| &r.file.source));
            deliver_sources(tab, of, sources, move |a, i| {
                let result = background::accept_file(result, |r| Some(&r.file.source));
                a.read_session_entry(i, result);
            });
        });
        if let Err(e) = started {
            self.read_session_entry(self.active, Err(e));
        }
    }

    fn read_session_entry(&mut self, i: usize, result: io::Result<Restored>) {
        let restored = match result {
            Ok(r) => r,
            Err(e) => return self.resumed(i, Err(e)),
        };
        let Restored { file, scan, digest, start, crlf, position } = restored;
        let t = &mut self.tabs[i];
        (t.view.top, t.view.caret, t.view.anchor) = position;
        t.buf.stamp = Some(file.stamp);
        t.buf.start = start;
        t.buf.crlf = crlf;
        if let Some(scan) = scan {
            return self.resumed(i, Ok((file, scan, digest)));
        }
        t.replace_bytes(Document::new(Snapshot::from_source(file.source.clone(), file.enc)), file.source.clone());
        t.buf.wanted = None;
        t.buf.parked = None;
        t.buf.external = None;
        t.buf.stale = false;
        t.buf.locked = file.readonly;
        t.buf.message.clear();
        self.start_scan(i, file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::Area;
    use std::{fs, sync::Arc};

    #[test]
    fn a_different_digest_refuses_the_restored_offsets() {
        let d = Area::new();
        let path = d.0.join("same-size.txt");
        fs::write(&path, b"new").unwrap();
        let opened = files::open(&path, Arc::new(|| {})).unwrap();
        let expected = crate::memory::sha256(b"old").unwrap();
        let result = read(opened, None, Some(expected), None, (0, 1, 1), &Default::default());
        assert!(result.is_err_and(|e| e.to_string().contains("內容與上次關閉時不同")));
    }

    #[test]
    fn a_change_after_the_first_page_prevents_large_file_restore() {
        let d = Area::new();
        let path = d.0.join("growing.txt");
        let file = fs::File::create_new(&path).unwrap();
        file.set_len(SMALL_FILE + 1).unwrap();
        let opened = files::open(&path, Arc::new(|| {})).unwrap();
        let stamp = opened.stamp;
        file.set_len(SMALL_FILE + 2).unwrap();
        let result = read(opened, Some(stamp), None, None, (0, 1, 1), &Default::default());
        assert!(result.is_err_and(|e| e.to_string().contains("讀取時變動")));
    }
}
