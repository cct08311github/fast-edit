//! Searching the text of the current tab.
use crate::app::{deliver, App};
use crate::background;
use crate::edit::Cmd;
use crate::files;
use crate::tab::{Tab, Version};
use crate::text::commas;
use fastedit_core::search::Query;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

impl App {
    pub fn find(&mut self, text: String, back: bool) {
        let match_case = self.match_case;
        let Tab { id: tab, buf, view, .. } = self.tab_mut();
        view.find_cancel.store(true, Ordering::Relaxed);
        view.find_cancel = Default::default();
        if text.is_empty() || buf.parked.is_some() {
            view.find_note.clear();
            return;
        }
        let enc = buf.doc.snapshot().enc;
        let q = match Query::new(&text, enc, match_case) {
            Ok(q) => Arc::new(q),
            Err(c) => {
                view.find_note = format!("{} 沒有「{c}」這個字", enc.name());
                return;
            }
        };
        view.find_note = "搜尋中…".into();
        let (a, b) = view.selection();
        let (snap, cancel, tab) = (buf.doc.snapshot().clone(), view.find_cancel.clone(), *tab);
        let of = Version::Revision(buf.token, buf.doc.revision());
        let started = background::spawn(move || {
            let hit = if back {
                q.prev(&snap, a, &cancel).and_then(|h| match h {
                    None => q.prev(&snap, snap.len(), &cancel),
                    h => Ok(h),
                })
            } else {
                q.next(&snap, b, &cancel).and_then(|h| match h {
                    None => q.next(&snap, 0, &cancel),
                    h => Ok(h),
                })
            };
            let n = q.len();
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let failed = hit.is_err();
            let hit = hit.ok().flatten();
            let c = cancel.clone();
            deliver(tab, of, move |a, i| {
                if c.load(Ordering::Relaxed) {
                    return;
                }
                a.found(i, hit, n, failed);
            });
            if hit.is_none() {
                return;
            }
            let t = Instant::now();
            if let Ok(Some(total)) = q.count(&snap, files::threads(), &cancel) {
                let secs = t.elapsed().as_secs_f32();
                deliver(tab, Version::Any, move |a, i| {
                    if !cancel.load(Ordering::Relaxed) {
                        a.tabs[i].view.find_note = format!("共 {} 筆（{secs:.2} 秒）", commas(total));
                    }
                });
            }
        });
        if started.is_err() {
            view.find_note = "系統資源不足，無法開始搜尋".into();
        }
    }

    fn found(&mut self, i: usize, hit: Option<u64>, n: u64, failed: bool) {
        let mut p = self.pane(i);
        p.view.find_note = match hit {
            Some(at) => {
                p.push(Cmd::Select(at, at + n));
                "計算筆數…".into()
            }
            None if failed => "讀取失敗".into(),
            None => "找不到".into(),
        };
    }
}
