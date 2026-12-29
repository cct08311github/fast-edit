//! A portable list of saved files, separate from the leased automatic
//! journal. No draft IDs, private file contents or recent-file history.
use super::*;
use crate::files::{self, SaveError};
use crate::instance;
use fastedit_core::session::{fits, MAX_BYTES, MAX_TABS, SPARE_TABS};
use std::collections::VecDeque;
use std::io::Read;

#[cfg(test)]
mod tests;

#[derive(Default, PartialEq, Eq)]
pub(super) enum Transfer {
    #[default]
    Idle,
    Reading,
    Writing,
}

impl Journal {
    pub(crate) fn manual_writing(&self) -> bool {
        self.manual == Transfer::Writing
    }
}

/// No tab is installed until the last question is accepted.
pub(crate) struct Import {
    session: Session,
    questions: VecDeque<String>,
}

enum Completed {
    Saved,
    Loaded(Import),
}

#[derive(Debug)]
struct Unconfirmed(io::Error);

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "請先確認工作階段檔是否已建立（{}）", self.0)
    }
}

impl std::error::Error for Unconfirmed {}

fn error_code(error: &io::Error) -> Option<i32> {
    error.raw_os_error().or_else(|| error.get_ref()?.downcast_ref::<Unconfirmed>()?.0.raw_os_error())
}

fn location_error(e: io::Error) -> io::Error {
    if e.raw_os_error().is_none() && e.kind() == io::ErrorKind::InvalidInput {
        io::Error::new(e.kind(), format!("工作階段檔需放在可直接存取的本機資料夾。{e}"))
    } else {
        e
    }
}

/// Apply the same rules before opening or publishing a portable list.
fn portable_list(generation: u64, session: &Session) -> io::Result<()> {
    if generation != 0 || session.tabs.is_empty() || !session.recent.is_empty()
        || session.tabs.iter().any(|e| {
            e.path.is_none() || e.backup.is_some() || e.previous_backup.is_some() || e.digest.is_some()
        })
    {
        return Err(io::Error::other("請選擇由「儲存工作階段」建立的檔案"));
    }
    Ok(())
}

fn read(path: &Path) -> io::Result<Import> {
    let pin = instance::local::pin(path).map_err(location_error)?;
    files::outside_private(pin.file())?;
    if pin.file().metadata()?.len() > MAX_BYTES as u64 {
        return Err(io::Error::other("工作階段檔超過大小上限"));
    }
    let mut bytes = Vec::new();
    pin.file().take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    drop(pin);
    let (generation, mut session) = Session::decode_generation(&bytes)?;
    portable_list(generation, &session)?;
    let questions = instance::session_questions(&mut session)?;
    Ok(Import { session, questions })
}

fn write(path: &Path, mut session: Session) -> io::Result<()> {
    // Refuse to produce a list that cannot be safely reopened. This only
    // checks names and drive mappings, never the files they point to.
    portable_list(0, &session)?;
    check_total(&session, SPARE_TABS, 0, true)?;
    instance::session_questions(&mut session)?;
    let encrypted = session.tabs.iter().any(|t| t.stamp.is_some_and(|s| s.encrypted));
    let snap = Snapshot::from_source(Source::from_bytes(session.encode()?, Enc::Utf8), Enc::Utf8);
    // Keep every parent pinned through publication. Do not resolve the
    // drive letter again or follow a junction when creating the sibling.
    let pin = instance::local::pin_parent(path).map_err(location_error)?;
    match files::save_new_local(&snap, pin, &crate::protection::Protection::new(encrypted)) {
        Ok(_) => Ok(()),
        Err(SaveError::Io(e) | SaveError::NoTemp(e)) => Err(e),
        Err(SaveError::Unconfirmed(e, _)) => Err(io::Error::new(e.kind(), Unconfirmed(e))),
        Err(_) => Err(io::Error::other("請選擇尚未使用的新檔名")),
    }
}

impl App {
    fn manual_session(&self) -> io::Result<Session> {
        let mut session = Session::default();
        for (i, t) in self.tabs.iter().enumerate() {
            let b = &t.buf;
            if b.temporary_file() || b.fixed.is_some() {
                continue;
            }
            if b.doc.dirty() || t.view.pending_edits() {
                return Err(io::Error::other("工作階段不含檔案內容。請先完成輸入並儲存修改"));
            }
            if b.is_blank() {
                continue;
            }
            if b.writing()
                || b.wanted().is_some()
                || b.restoring()
                || b.converting()
                || b.comparing()
                || (b.state == State::Loading && b.parked.is_none())
            {
                return Err(io::Error::other("有頁籤正在處理檔案，請稍後再試"));
            }
            let mut entry = t.session_entry()?.ok_or_else(|| io::Error::other("請先儲存未命名的頁籤"))?;
            entry.digest = None;
            entry.untitled = 0;
            if i == self.active {
                session.active = session.tabs.len();
            }
            session.tabs.push(entry);
        }
        if session.tabs.is_empty() {
            return Err(io::Error::other("沒有可儲存的檔案頁籤。暫時檔案與空白頁不會加入工作階段"));
        }
        Ok(session)
    }

    fn begin_manual(&mut self, transfer: Transfer) -> bool {
        if self.journal.starting() || self.journal.manual != Transfer::Idle || self.quit || self.round.is_some() {
            self.ask(self.id(), Ask::error(crate::diagnostics::Stage::Session, None, "目前無法處理工作階段，請稍後再試".into()));
            return false;
        }
        self.journal.manual = transfer;
        true
    }

    fn manual_failed(&mut self, error: io::Error) {
        let action = if self.journal.manual_writing() {
            self.carry_on();
            "儲存"
        } else {
            "載入"
        };
        self.journal.manual = Transfer::Idle;
        self.ask(self.id(), Ask::error(crate::diagnostics::Stage::Session, error_code(&error), format!("無法{action}工作階段（{error}）")));
    }

    pub fn save_session_file(&mut self, path: PathBuf) {
        if !self.begin_manual(Transfer::Writing) {
            return;
        }
        if self.holder_path(&path).is_some() {
            return self.manual_failed(io::Error::other("這個名稱已由其他頁籤使用"));
        }
        let session = match self.manual_session() {
            Ok(session) => session,
            Err(e) => return self.manual_failed(e),
        };
        self.run_manual(move || write(&path, session).map(|()| Completed::Saved));
    }

    pub fn load_session_file(&mut self, path: PathBuf) {
        if self.begin_manual(Transfer::Reading) {
            self.run_manual(move || read(&path).map(Completed::Loaded));
        }
    }

    fn run_manual(&mut self, job: impl FnOnce() -> io::Result<Completed> + Send + std::panic::UnwindSafe + 'static) {
        let writing = self.journal.manual_writing();
        if let Err(e) = background::spawn(move || {
            // In builds that unwind, a failed worker must release the
            // transfer too. An interrupted write may already have landed.
            let result = std::panic::catch_unwind(job).unwrap_or_else(|_| {
                let e = io::Error::other("工作階段處理中斷");
                Err(if writing { io::Error::other(Unconfirmed(e)) } else { e })
            });
            post(move |a| {
                a.in_background(|a| {
                    if !writing && a.cancel_import_for_close() {
                        return;
                    }
                    match result {
                        Ok(Completed::Saved) => {
                            a.journal.manual = Transfer::Idle;
                            a.tab_mut().buf.message = "已儲存工作階段，未包含暫時檔案與檔案內容".into();
                        }
                        Ok(Completed::Loaded(batch)) => a.begin_import(batch),
                        Err(e) => a.manual_failed(e),
                    }
                });
                if writing {
                    a.advance();
                }
            });
        }) {
            self.manual_failed(e);
        }
    }

    fn cancel_import_for_close(&mut self) -> bool {
        if !self.quit && self.round.is_none() {
            return false;
        }
        self.journal.manual = Transfer::Idle;
        self.tab_mut().buf.message = "因正在關閉，已取消載入工作階段。請稍後再試".into();
        true
    }

    fn begin_import(&mut self, mut batch: Import) {
        if !batch.questions.is_empty() {
            // No reason to ask about a batch we already know cannot fit.
            self.retain_new_tabs(&mut batch.session);
            if batch.session.tabs.is_empty() {
                batch.questions.clear();
            } else if let Err(e) = self.check_room(&batch.session) {
                return self.manual_failed(e);
            }
        }
        self.next_import(Box::new(batch));
    }

    pub fn answer_import(&mut self, batch: Box<Import>, yes: bool) {
        if self.journal.manual != Transfer::Reading {
            return;
        }
        if yes {
            self.next_import(batch);
        } else {
            self.journal.manual = Transfer::Idle;
        }
    }

    fn next_import(&mut self, mut batch: Box<Import>) {
        if self.cancel_import_for_close() {
            return;
        }
        if let Some(text) = batch.questions.pop_front() {
            self.ask(self.id(), Ask::Import(batch, text));
            return;
        }
        self.journal.manual = Transfer::Idle;
        if let Err(e) = self.import_tabs(batch.session) {
            self.manual_failed(e);
        }
    }

    fn retain_new_tabs(&self, session: &mut Session) {
        // Session::decode_generation already rejects duplicate path keys
        // within a file. These are the ones claimed by this window.
        let known = self.claimed_paths();
        if !known.is_empty() {
            session.tabs.retain(|t| t.path.as_ref().is_some_and(|p| !known.contains(&path_key(p))));
            // The current document keeps focus, even if the saved active
            // entry has just been removed as a duplicate.
            session.active = 0;
        }
    }

    fn import_tabs(&mut self, mut session: Session) -> io::Result<()> {
        // Recheck both names and room after the last consent prompt.
        self.retain_new_tabs(&mut session);
        if session.tabs.is_empty() {
            self.tab_mut().buf.message = "工作階段中的檔案都已開啟".into();
            return Ok(());
        }
        self.check_room(&session)?;
        let before = self.id();
        self.merge_tabs(&session);
        if self.id() != before {
            self.shown();
        }
        Ok(())
    }

    /// Reserve room for every durable draft, including a draft typed while
    /// a different file is opening. Avoid encoding an 8 MiB journal on the UI
    /// thread. The format bounds are checked against the encoder in core.
    fn check_room(&self, session: &Session) -> io::Result<()> {
        let room = self.room();
        check_total(session, room.tabs, room.bytes, room.recent)
    }

    /// What the open tabs and the recent list already take of a record.
    pub(crate) fn room(&self) -> Room {
        let mut tabs = self.tabs.len() - usize::from(self.pristine()) + SPARE_TABS;
        let mut bytes = 0;
        for t in &self.tabs {
            let b = &t.buf;
            if b.path.is_none() && b.wanted().is_some() && (b.doc.dirty() || t.view.pending_edits()) {
                tabs += 1;
            }
            bytes += t.path_bytes();
        }
        if self.recent_files.on {
            bytes += self.recent_files.files.iter().map(|p| 4 + p.to_string_lossy().len()).sum::<usize>();
        }
        Room { tabs, bytes, recent: self.recent_files.on }
    }

    /// Said once, however many were turned away.
    pub(crate) fn refuse_full(&mut self) {
        let why = format!("最多同時開啟 {} 個檔案（檔案路徑很長時會更少），多出的沒有開啟", MAX_TABS - SPARE_TABS);
        if !self.modals.iter().any(|m| matches!(&m.ask, Ask::Error(said) if *said == why)) {
            self.ask(self.id(), Ask::error(crate::diagnostics::Stage::Open, None, why));
        }
    }
}

pub(crate) struct Room {
    tabs: usize,
    bytes: usize,
    recent: bool,
}

impl Room {
    /// Tabs, with those kept spare, and bytes of names.
    pub(super) fn used(&self) -> (usize, usize) {
        (self.tabs, self.bytes)
    }

    /// Counts one more file in, unless the record could not hold it. `tab`
    /// is false when the file goes into a tab that is already counted.
    pub(crate) fn take(&mut self, tab: bool, path: &Path) -> bool {
        // It will also enter the recent list.
        let text = path.to_string_lossy().len();
        let tabs = self.tabs + usize::from(tab);
        let bytes = self.bytes + text + if self.recent { 4 + text } else { 0 };
        let fits = fits(tabs, bytes);
        if fits {
            (self.tabs, self.bytes) = (tabs, bytes);
        }
        fits
    }
}

// An exported list must also fit when imported into an empty window.
fn check_total(session: &Session, existing: usize, previous_bytes: usize, recent: bool) -> io::Result<()> {
    let count = session.tabs.len() + existing;
    let mut sizes: Vec<_> = session.tabs.iter().filter_map(|e| e.path.as_ref()).map(String::len).collect();
    let mut bytes = previous_bytes + sizes.iter().sum::<usize>();
    if recent {
        // At most RECENT of these names can be added at once. Allow any
        // order of activation, saving or closing, including longest last.
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        bytes += sizes.into_iter().take(fastedit_core::shelf::RECENT).map(|n| n + 4).sum::<usize>();
    }
    if !fits(count, bytes) {
        return Err(io::Error::other("超過工作階段容量上限，請先關閉部分頁籤"));
    }
    Ok(())
}
