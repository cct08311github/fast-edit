//! Background format changes. Reinterpretation only replaces the index.
//! Rewriting prepares a new private source and commits one undoable step.
use crate::app::{deliver_sources, repaint_later, App, Ask};
use crate::background;
use crate::files::{self, Stamp};
use crate::tab::{Act, Buffer, Op, State, Tab, Version};
use crate::view::View;
use fastedit_core::convert::{convert, Eol, Report, Target};
use fastedit_core::tree::Format;
use fastedit_core::{Document, Enc, Snapshot, SMALL_FILE};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Read(Enc),
    Rewrite(Target),
}

pub struct Pending {
    action: Action,
    cancel: Arc<AtomicBool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
impl Buffer {
    pub(crate) fn pretend_converting(&mut self) -> Op {
        self.begin_conversion(Pending { action: Action::Rewrite(Target::Encoding { enc: Enc::Utf16Be, bom: true }), cancel: Default::default() })
    }
}

impl Buffer {
    pub fn cancel_change(&mut self) -> bool {
        if !self.end_conversion() {
            return false;
        }
        self.message = "已取消編碼或換行變更".into();
        true
    }

    fn format(&self) -> Format {
        let eol = if self.doc.snapshot().cr_only() {
            Eol::Cr
        } else if self.crlf {
            Eol::CrLf
        } else {
            Eol::Lf
        };
        Format { start: self.start, eol }
    }

    /// Used by both conversion and history traversal. A subsequent edit
    /// still has the same base, even if it removed every original byte.
    pub fn follow_format(&mut self, v: &mut View) {
        let s = self.doc.snapshot();
        let Some(base) = s.base().filter(|src| !Arc::ptr_eq(src, &self.source)) else { return };
        let Some(format) = s.format() else { return };
        self.source = base.clone();
        self.start = format.start;
        self.crlf = format.eol == Eol::CrLf;
        self.location_ticket += 1;
        self.destination.at = None;
        self.message.clear();
        refresh(v);
    }
}

fn refresh(v: &mut View) {
    v.invalidate_find();
    v.clear_texts();
    v.rows.clear();
    v.goal_x = None;
    v.x = 0.0;
}

fn position(t: &Tab) -> [u64; 3] {
    [t.view.top, t.view.caret, t.view.anchor]
}

fn place(v: &mut View, s: &Snapshot, old_top: u64, [top, caret, anchor]: [u64; 3]) {
    v.top = if v.top == old_top {
        top
    } else {
        // The newly scrolled byte offset belongs to the old encoding.
        // Reveal the mapped caret, retrying on paint if its page is cold.
        v.reveal = true;
        s.row_start(caret, crate::view::UI).unwrap_or(0)
    };
    (v.caret, v.anchor) = (caret, anchor);
}

fn ready(t: &Tab) -> bool {
    let b = &t.buf;
    b.fixed.is_none()
        && b.parked.is_none()
        && t.can_start(Act::ApplyConversion)
        && !b.guessing
        && !b.copy_asked
        && matches!(b.state, State::Ready | State::ReadOnly)
        && b.source.index().is_some()
        && t.view.queue.is_empty()
        && t.view.comp.is_none()
}

struct Request {
    /// The conversion it belongs to.
    op: Op,
    action: Action,
    cancel: Arc<AtomicBool>,
    token: u64,
    revision: u64,
    positions: [u64; 3],
    before: Format,
    path: Option<PathBuf>,
    stamp: Option<Stamp>,
    protection: Arc<crate::protection::Protection>,
    observed: bool,
    local_only: bool,
    source: u64,
    paged_original: bool,
}

pub struct Warning {
    request: Request,
    report: Report,
}

fn issues(r: &Report) -> String {
    let mut text = format!(
        "無法辨識 {} 處，無法表示 {} 處，無法原樣轉回 {} 處，Big5 造字或擴充區 {} 處。",
        r.invalid, r.unmappable, r.irreversible, r.warnings
    );
    text.push_str("\n\n各類前 4 處（檔案開頭為位元組 0）");
    for sample in &r.samples {
        text.push_str(&format!("\n位元組 {}　{}", sample.offset, sample.kind));
    }
    text
}

impl Warning {
    pub fn message(&self) -> String {
        format!("{}\n\n造字或擴充字在不同電腦上可能顯示不同。仍要轉換嗎？可以復原，原檔在儲存前不會改變。", issues(&self.report))
    }
}

enum Output {
    Rejected(Report),
    Warn(Report),
    Unchanged,
    Read(Snapshot, Format, [u64; 3]),
    Ready(Snapshot, Format, [u64; 3]),
}

fn output_snapshot(output: &Output) -> Option<&Snapshot> {
    match output {
        Output::Read(s, ..) | Output::Ready(s, ..) => Some(s),
        _ => None,
    }
}

fn change_sources(input: &Snapshot, result: &io::Result<Output>) -> background::Sources {
    background::Sources::snapshots(input, result.as_ref().ok().and_then(output_snapshot))
}

fn indexed_format(s: &Snapshot, default: Eol) -> io::Result<Format> {
    let ix = s.base().and_then(|src| src.index()).ok_or(io::ErrorKind::InvalidData)?;
    let eol = if ix.cr_only {
        Eol::Cr
    } else {
        match ix.first_crlf {
            Some(true) => Eol::CrLf,
            Some(false) => Eol::Lf,
            None => default,
        }
    };
    let start = s.signature().ok_or(io::ErrorKind::InvalidData)?;
    Ok(Format { start, eol })
}

impl Request {
    fn new(t: &Tab, op: Op, pending: &Pending) -> Self {
        let b = &t.buf;
        Self {
            op,
            action: pending.action,
            cancel: pending.cancel.clone(),
            token: b.token,
            revision: b.doc.revision(),
            positions: position(t),
            before: b.format(),
            path: b.path.clone(),
            stamp: b.stamp,
            protection: b.protection.clone(),
            observed: false,
            local_only: b.local_only,
            source: b.source.id(),
            paged_original: b.state == State::ReadOnly,
        }
    }

    fn valid(&self, t: &Tab) -> bool {
        let b = &t.buf;
        self.token == b.token
            && self.revision == b.doc.revision()
            && self.source == b.source.id()
            && self.path == b.path
            && self.stamp == b.stamp
            && self.local_only == b.local_only
            && self.positions[1..] == position(t)[1..]
            && self.before == b.format()
            && (!matches!(self.action, Action::Rewrite(_)) || !(b.read_only || b.locked))
            && ready(t)
            && self.paged_original == (b.state == State::ReadOnly)
    }

    fn unchanged(&self) -> io::Result<()> {
        if self.paged_original {
            let path = self.path.as_deref().ok_or(io::ErrorKind::NotFound)?;
            if Some(Stamp::probe(path, self.local_only)?) != self.stamp {
                return Err(io::Error::other("原檔已有變更，請先重新載入"));
            }
        }
        Ok(())
    }

    fn output_encrypted(&mut self, bytes: u64, probe: impl FnOnce(&Self) -> io::Result<bool>) -> io::Result<bool> {
        if bytes <= SMALL_FILE {
            return Ok(false);
        }
        let encrypted = probe(self)?;
        if encrypted && !self.stamp.is_some_and(|s| s.encrypted) {
            // The requirement belongs to the original, even if the private
            // copy, indexing or the eventual history step fails.
            self.protection.require();
            self.observed = true;
        }
        Ok(encrypted || self.protection.required())
    }

    fn run(&mut self, s: &Snapshot, confirmed: Option<Report>) -> io::Result<Output> {
        let target = match self.action {
            Action::Read(enc) => {
                self.unchanged()?;
                let old = s.base().ok_or(io::ErrorKind::InvalidInput)?;
                let src = if s.enc == enc { old.clone() } else { old.reinterpret(enc, &self.cancel)? };
                let result = Snapshot::from_source(src, enc);
                let format = indexed_format(&result, Eol::CrLf)?;
                let [top, caret, anchor] = self.positions;
                let (top, caret, anchor) =
                    crate::session::position(&result, format.start, (top, caret, anchor)).ok_or(io::ErrorKind::UnexpectedEof)?;
                self.unchanged()?;
                return Ok(Output::Read(result, format, [top, caret, anchor]));
            }
            Action::Rewrite(target) => target,
        };
        if self.paged_original {
            return Err(io::Error::other("尚未建立可供復原的本機副本"));
        }
        let report = if let Some(report) = confirmed {
            report
        } else {
            let r = convert(s, target, self.positions, &mut io::sink(), &self.cancel)?;
            if r.errors != 0 {
                return Ok(Output::Rejected(r));
            }
            if !r.changed && !matches!(target, Target::Newlines(eol) if eol != self.before.eol) {
                return Ok(Output::Unchanged);
            }
            if r.warnings != 0 {
                return Ok(Output::Warn(r));
            }
            r
        };
        let encrypted = self.output_encrypted(report.bytes.max(s.len()), |r| {
            files::must_encrypt(r.stamp, r.path.as_deref(), r.local_only)
        })?;
        let src = files::converted(s, target, self.positions, &report, &self.cancel, repaint_later(), encrypted)?;
        let (enc, default) = match target {
            Target::Encoding { enc, .. } => (enc, self.before.eol),
            Target::Newlines(eol) => (s.enc, eol),
        };
        let result = Snapshot::from_source(src, enc);
        let format = indexed_format(&result, default)?;
        Ok(Output::Ready(result, format, report.positions))
    }
}

impl App {
    pub fn can_change_format(&self) -> bool {
        let t = self.tab();
        ready(t) && t.can_start(Act::Convert) && self.round.is_none() && !self.quit
    }

    pub fn change_format(&mut self, action: Action) {
        if !self.can_change_format() {
            return;
        }
        let t = self.tab_mut();
        let b = &mut t.buf;
        if matches!(action, Action::Rewrite(_)) && (b.read_only || b.locked) {
            b.message = "唯讀文件不能轉換編碼或換行格式".into();
            return;
        }
        if matches!(action, Action::Read(_)) && !b.can_reinterpret() {
            b.explain_reinterpret();
            return;
        }
        b.begin_conversion(Pending { action, cancel: Default::default() });
        if matches!(action, Action::Rewrite(_)) && b.state == State::ReadOnly {
            let tab = t.id;
            self.make_copy(tab);
            return;
        }
        self.queue_change(self.active, None);
    }

    pub(crate) fn after_copy(&mut self, i: usize, same: bool) {
        let t = &mut self.tabs[i];
        if !t.buf.converting() {
            return;
        }
        if !same || !ready(t) || t.buf.read_only || t.buf.locked || self.quit || self.round.is_some() {
            t.buf.end_conversion();
            t.buf.message = "複製期間原檔或輸入已改變，未轉換".into();
            return;
        }
        self.queue_change(i, None);
    }

    fn queue_change(&mut self, i: usize, confirmed: Option<Warning>) {
        let t = &mut self.tabs[i];
        let Some((op, pending)) = t.buf.conversion() else { return };
        // Both passes must map the same offsets, including the original
        // viewport. A scroll during confirmation must not change the report.
        let (mut request, confirmed) = match confirmed {
            Some(Warning { request, report }) => (request, Some(report)),
            None => (Request::new(t, op, pending), None),
        };
        let input = t.buf.doc.snapshot().clone();
        let path = request.path.clone().unwrap_or_default();
        let tab = t.id;
        t.buf.message = match (request.action, &confirmed) {
            (Action::Read(_), _) => "正在重新解讀，按 Esc 取消",
            (_, None) => "正在檢查整份文件並轉換，按 Esc 取消",
            (_, Some(_)) => "正在轉換，按 Esc 取消",
        }
        .into();
        let started = background::scan_job(&path, tab, input.len() > SMALL_FILE, move || {
            let result = request.run(&input, confirmed);
            if request.observed || !request.cancel.load(Ordering::Relaxed) {
                let sources = change_sources(&input, &result);
                deliver_sources(tab, Version::Content(request.token), sources, move |a, i| {
                    let result = background::accept_file(result, |output| output_snapshot(output).and_then(Snapshot::base));
                    a.changed_format(i, request, input, result);
                });
            }
        });
        if let Err(e) = started {
            t.buf.end_conversion();
            t.buf.message = "無法啟動編碼工作，文件未變更".into();
            self.ask(tab, Ask::error(crate::diagnostics::Stage::Convert, e.raw_os_error(), format!("無法啟動編碼工作，文件未變更。\n\n{e}")));
        }
    }

    /// Stale answers must not cancel a later operation in the same tab.
    fn current_change(&mut self, i: usize, request: &Request) -> bool {
        let t = &mut self.tabs[i];
        if !t.buf.conversion().is_some_and(|(op, _)| op == request.op) {
            return false;
        }
        if !request.valid(t) || self.round.is_some() || self.quit {
            t.buf.end_conversion();
            t.buf.message = "文件、選取範圍或操作已改變，未套用格式變更".into();
            return false;
        }
        true
    }

    pub fn check_warning(&mut self, tab: u64, warning: &Warning) -> bool {
        self.at(tab).is_some_and(|i| self.current_change(i, &warning.request))
    }

    pub fn confirm_conversion(&mut self, tab: u64, warning: Warning, yes: bool) {
        let Some(i) = self.at(tab) else { return };
        if !self.current_change(i, &warning.request) {
            return;
        }
        if yes {
            self.queue_change(i, Some(warning));
        } else {
            self.tabs[i].buf.cancel_change();
        }
    }

    fn changed_format(&mut self, i: usize, request: Request, input: Snapshot, result: io::Result<Output>) {
        // Validate against the old stamp first. A cancelled operation may
        // still have observed encryption on this same source.
        let current = self.current_change(i, &request);
        if request.observed {
            let tab = self.tabs[i].id;
            self.tabs[i].buf.observed_encryption(tab, request.token, request.path.as_deref(), request.stamp);
        }
        if !current {
            change_sources(&input, &result).release((input, result));
            return;
        }
        let t = &mut self.tabs[i];
        let tab = t.id;
        let name = t.full_name();
        let (b, v) = (&mut t.buf, &mut t.view);
        // The conversion stays under way while its warning is asked about.
        if !matches!(result, Ok(Output::Warn(_))) {
            b.settle(request.op);
        }
        b.message.clear();
        match result {
            Err(e) => self.ask(tab, Ask::error(crate::diagnostics::Stage::Convert, e.raw_os_error(), format!("{name}\n\n無法完成編碼或換行變更，文件未變更。\n\n{e}"))),
            Ok(Output::Rejected(report)) => {
                self.ask(tab, Ask::error(crate::diagnostics::Stage::Convert, None, format!("{name}\n\n已停止轉換，原始內容不變。\n\n{}", issues(&report))))
            }
            Ok(Output::Warn(report)) => self.ask(tab, Ask::Conversion(Box::new(Warning { request, report }))),
            Ok(Output::Unchanged) => b.message = "文件已使用此格式".into(),
            Ok(Output::Read(s, format, pos)) => {
                if !b.can_reinterpret() || !b.doc.snapshot().same_as(&input) {
                    b.explain_reinterpret();
                    background::Sources::one(s.base()).release(s);
                    return;
                }
                let Some(src) = s.base().cloned() else { return };
                let enc = s.enc;
                t.replace_bytes(Document::new(s), src);
                let b = &mut t.buf;
                b.start = format.start;
                b.crlf = format.eol == Eol::CrLf;
                b.location_ticket += 1;
                b.destination.at = None;
                refresh(&mut t.view);
                place(&mut t.view, b.doc.snapshot(), request.positions[0], pos);
                b.message = format!("已用 {} 重新解讀，檔案內容不變", enc.name());
                if let (Some(path), Some(stamp)) = (&b.path, b.stamp) {
                    if !crate::watch::watch(tab, b.token, path.clone(), stamp, b.local_only) {
                        b.message += "。目前無法監看外部變更";
                    }
                }
                background::Sources::one(input.base()).release(input);
            }
            Ok(Output::Ready(s, format, pos)) => {
                let held = s.base().cloned();
                if let Err(e) = b.doc.converted(&input, s, request.before, format, v.caret) {
                    background::Sources::one(held.as_ref()).release(held);
                    return self.ask(tab, Ask::error(crate::diagnostics::Stage::Convert, None, format!("{name}\n\n{e}")));
                }
                b.follow_format(v);
                place(v, b.doc.snapshot(), request.positions[0], pos);
                b.message = "已轉換，可用 Ctrl+Z 復原。尚未儲存".into();
            }
        }
    }
}

#[cfg(test)]
mod tests;
