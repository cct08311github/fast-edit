//! The pipe supplies data only. All decisions that need the user are
//! made in the window, after acknowledging an accepted request.
use super::resolve::{resolve, Resolved};
use super::{listener::Permit, local, location, network};
use network::Drives;
use crate::app::{deliver, App, Ask};
use crate::background;
use crate::files;
use crate::tab::{Buffer, State, Version};
use crate::text::plain;
use fast_protocol::{Code, Open};
use fastedit_core::session::Session;
use fastedit_core::tabs::ASK_ABOVE;
use fastedit_core::SMALL_FILE;
use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    pub temporary: bool,
    pub local_only: bool,
    pub at: Option<(u64, u64)>,
}

/// A prompt about an unresolved location always requires evidence from
/// the original check. An unreadable mapping cannot match a later one.
enum DriveCheck {
    NotRequired,
    Exact(network::Mapping),
    Unavailable,
}

struct Wanted {
    path: PathBuf,
    mapped: Option<String>,
    seen: DriveCheck,
    destination: Destination,
}

impl Wanted {
    fn confirmed(self, drives: &mut Drives) -> Result<PathBuf, PathBuf> {
        let name = self.path.to_string_lossy();
        if let Some(unc) = self.mapped {
            if drives.mapped(&name).as_ref() != Some(&unc) {
                return Err(self.path);
            }
            // No drive lookup in the worker, watcher or a later session.
            return Ok(PathBuf::from(unc));
        }
        let unchanged = match self.seen {
            DriveCheck::NotRequired => true,
            DriveCheck::Exact(mapping) => drives.mapping(&name) == Some(mapping),
            DriveCheck::Unavailable => false,
        };
        if !unchanged || (self.destination.local_only && drives.remote(&name).is_some()) {
            return Err(self.path);
        }
        Ok(self.path)
    }
}

#[test]
fn a_mapping_must_still_have_the_confirmed_share_before_dispatch() {
    let drive = |target| Drives::simulated(b'X', target);
    let root = r"\Device\Mup\host\share\base";
    let path = r"X:\File.txt";
    let wanted = || Wanted {
        path: path.into(),
        mapped: Some(drive(root).mapped(path).unwrap()),
        seen: DriveCheck::NotRequired,
        destination: Destination::default(),
    };
    for other in [
        r"\Device\Mup\other\share\base",
        r"\Device\Mup\host\second\base",
        r"\Device\Mup\host\share\other",
        r"\Device\HarddiskVolume1",
    ] {
        assert_eq!(wanted().confirmed(&mut drive(other)), Err(PathBuf::from(path)));
    }
    assert_eq!(wanted().confirmed(&mut drive(root)), Ok(PathBuf::from(r"\\host\share\base\File.txt")));
}

#[test]
fn an_unknown_or_local_drive_cannot_silently_change_to_a_server() {
    let path = r"X:\file.txt";
    let wanted = |seen, local_only| Wanted {
        path: path.into(),
        mapped: None,
        seen,
        destination: Destination { local_only, ..Default::default() },
    };
    let observed = |target| DriveCheck::Exact(Drives::simulated(b'X', target).mapping(path).unwrap());
    let local_seen = || observed(r"\Device\HarddiskVolume1");
    let unknown_seen = || observed(r"\Device\Unknown");
    let mut remote = Drives::simulated(b'X', r"\Device\Mup\Host\Share");
    for item in [wanted(local_seen(), false), wanted(unknown_seen(), false), wanted(DriveCheck::NotRequired, true)] {
        assert_eq!(item.confirmed(&mut remote), Err(path.into()));
    }
    let mut local = Drives::simulated(b'X', r"\Device\HarddiskVolume1");
    assert_eq!(wanted(local_seen(), false).confirmed(&mut local), Ok(path.into()));
    assert_eq!(wanted(DriveCheck::NotRequired, true).confirmed(&mut local), Ok(path.into()));
    let mut unsure = Drives::simulated(b'X', r"\Device\Unknown");
    assert_eq!(wanted(DriveCheck::NotRequired, true).confirmed(&mut unsure), Err(path.into()));
    assert_eq!(wanted(unknown_seen(), false).confirmed(&mut unsure), Ok(path.into()));
    local.set(b'X', r"\Device\HarddiskVolume2");
    unsure.set(b'X', r"\Device\UnknownB");
    assert_eq!(wanted(local_seen(), false).confirmed(&mut local), Err(path.into()));
    assert_eq!(wanted(unknown_seen(), false).confirmed(&mut unsure), Err(path.into()));
}

#[test]
fn a_later_mapping_cannot_supply_missing_evidence_from_the_question() {
    let path = r"X:\file.txt";
    for target in [r"\Device\HarddiskVolume1", r"\Device\Unknown", r"\Device\Mup\host\share", r"\??\X:\cycle"] {
        let item = Wanted {
            path: path.into(),
            mapped: None,
            seen: DriveCheck::Unavailable,
            destination: Destination::default(),
        };
        assert_eq!(item.confirmed(&mut Drives::simulated(b'X', target)), Err(path.into()));
    }
}

#[test]
fn a_batch_keeps_the_resolved_local_mapping_through_the_network_prompt() {
    use super::resolve::Walk;
    use fast_protocol::{FileRef, Place};
    let _one = crate::window::posted_alone();
    let names = [r"X:\one.txt", r"\\host\share\remote", r"Z:\two.txt", r"Y:\three.txt"];
    let open = Open {
        files: names.map(|name| Place { file: FileRef::new(name), line: None, column: None, page: None }).to_vec(),
        temporary: false,
    };
    let mut drives = Drives::simulated(b'X', r"\Device\HarddiskVolume1");
    drives.set(b'Y', r"\Device\HarddiskVolume2");
    drives.set(b'Z', r"\??\X:\dir");
    let slot = Permit::for_open(&open).unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    let mut batch = Batch::checked_with(open, slot, until, &mut drives, |_, _| Walk::Direct).ok().unwrap();
    assert_eq!(batch.questions.len(), 1);
    assert_eq!(batch.pending[2].path, Path::new(r"X:\dir\two.txt"));
    drives.set(b'X', r"\Device\HarddiskVolume3");
    let results: Vec<_> = batch.pending.drain(..).map(|request| request.confirmed(&mut drives)).collect();
    assert_eq!(results, [Err(names[0].into()), Ok(names[1].into()), Err(r"X:\dir\two.txt".into()), Ok(names[3].into())]);
    drop(batch);
    Permit::assert_empty();
}

#[test]
fn consecutive_dispatches_on_the_same_drive_each_recheck_the_mapping() {
    use super::resolve::Walk;
    use fast_protocol::{FileRef, Place};
    let _one = crate::window::posted_alone();
    let names = [r"X:\one.txt", r"X:\two.txt", r"X:\three.txt"];
    let open = Open {
        files: names.map(|name| Place { file: FileRef::new(name), line: None, column: None, page: None }).to_vec(),
        temporary: false,
    };
    let slot = Permit::for_open(&open).unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    let disk = r"\Device\HarddiskVolume1";
    let mut original = Drives::simulated(b'X', disk);
    let mut batch = Batch::checked_with(open, slot, until, &mut original, |_, _| Walk::Direct).ok().unwrap();
    assert!(batch.questions.is_empty());
    let mut targets = [disk, r"\Device\HarddiskVolume2", disk].into_iter();
    let mut fresh = || Drives::simulated(b'X', targets.next().unwrap());
    let actual: Vec<_> = std::iter::from_fn(|| batch.next_confirmed(&mut fresh)).map(|(path, _)| path).collect();
    assert_eq!(actual, [Ok(names[0].into()), Err(names[1].into()), Ok(names[2].into())]);
    assert_eq!(targets.next(), None);
    drop(batch);
    Permit::assert_empty();
}

#[test]
fn only_unchanged_protocol_paths_can_be_queued() {
    for path in [r"C:\folder\item", r"\\host\share\item"] {
        assert_eq!(checked_path(path).unwrap().as_os_str(), path);
    }
    for path in [r"C:\folder\..\item", r"C:\file:stream", r"C:/item", r"C:\NUL.txt", r"\\host\share\file."] {
        assert_eq!(checked_path(path), Err(Code::PATH), "{path}");
    }
}

fn named_server(host: &str) -> bool {
    !host.is_empty() && !host.chars().any(char::is_whitespace) && plain(host) == host
}

// A mapping or link can add components not present in the request.
// Reject any spelling that Windows would silently change.
fn checked_path(name: &str) -> Result<PathBuf, Code> {
    if !fast_protocol::is_path_accepted(name) {
        return Err(Code::PATH);
    }
    let path = files::disk_path(Path::new(name)).map_err(|_| Code::PATH)?;
    if path.as_os_str() != name {
        return Err(Code::PATH);
    }
    Ok(path)
}

pub(crate) struct Batch {
    pending: VecDeque<Wanted>,
    questions: VecDeque<String>,
    _slot: Permit,
}

impl Batch {
    /// Only the components of one path may share a drive lookup. The previous
    /// dispatch may have yielded to another window, even in the same slice.
    fn next_confirmed(&mut self, fresh: impl FnOnce() -> Drives) -> Option<(Result<PathBuf, PathBuf>, Destination)> {
        let item = self.pending.pop_front()?;
        let destination = item.destination;
        Some((item.confirmed(&mut fresh()), destination))
    }

    /// `Code::BUSY` once `until` has passed: by then the sender has been, or is
    /// about to be, told that nothing was taken.
    pub(super) fn checked(open: Open, slot: Permit, until: Instant) -> Result<Self, Code> {
        Self::checked_with(open, slot, until, &mut Drives::default(), |path, drives| local::walk(path, drives, until))
    }

    fn checked_with(
        open: Open, mut slot: Permit, until: Instant, drives: &mut Drives,
        mut walk: impl FnMut(&str, &mut Drives) -> super::resolve::Walk,
    ) -> Result<Self, Code> {
        let mut servers = BTreeSet::new();
        let mut unsure = Vec::new();
        let mut pending = VecDeque::with_capacity(open.files.len());
        let in_time = || if Instant::now() < until { Ok(()) } else { Err(Code::BUSY) };
        for place in open.files {
            in_time()?;
            let name = &place.file.path;
            let mut path = checked_path(name)?;
            let server = drives.remote(name);
            let (mut mapped, mut local_only, mut why) = (None, false, None);
            match &server {
                // A disk of a kind not known here is for the person to decide.
                Some(host) if host.is_empty() && name.as_bytes().get(1) == Some(&b':') => why = Some("無法判斷磁碟的種類"),
                Some(host) => {
                    if !named_server(host) {
                        return Err(Code::PATH);
                    }
                    if !name.starts_with(r"\\") {
                        let unc = drives.mapped(name).ok_or(Code::PATH)?;
                        checked_path(&unc)?;
                        slot.reserve(unc.len())?;
                        mapped = Some(unc);
                    }
                    servers.insert(host.clone());
                }
                // This runs on the pipe's thread, never the window's.
                None => match resolve(name, drives, &mut walk, network::volume_letter) {
                    Resolved::Local(actual) => {
                        local_only = true;
                        if actual != *name {
                            path = checked_path(&actual)?;
                            slot.reserve(actual.len())?;
                        }
                    }
                    Resolved::Network(unc) => match drives.remote(&unc).filter(|host| named_server(host)) {
                        Some(host) if checked_path(&unc).is_ok() => {
                            slot.reserve(unc.len())?;
                            servers.insert(format!("{host}（由本機的連結指向）"));
                            path = unc.into();
                        }
                        _ => why = Some("連結指向無法確認的網路位置"),
                    },
                    Resolved::Invalid => return Err(Code::PATH),
                    Resolved::Unsure(reason) => why = Some(reason),
                },
            }
            let seen = if let Some(why) = why {
                if let Some(mapping) = drives.mapping(name) {
                    slot.reserve(mapping.iter().map(|s| s.len()).sum())?;
                    unsure.push(format!("{}（{why}）", plain(name)));
                    DriveCheck::Exact(mapping)
                } else {
                    unsure.push(format!("{}（{why}，無法核對磁碟對應，本次將略過）", plain(name)));
                    DriveCheck::Unavailable
                }
            } else if local_only {
                // Even two local disks can contain the same name. Check the drive
                // actually used by the worker after resolving SUBST and links.
                let mapping = drives.mapping(path.to_str().ok_or(Code::PATH)?).ok_or(Code::PATH)?;
                slot.reserve(mapping.iter().map(|s| s.len()).sum())?;
                DriveCheck::Exact(mapping)
            } else {
                DriveCheck::NotRequired
            };
            let at = (place.line.is_some() || place.column.is_some()).then(|| (place.line.unwrap_or(1), place.column.unwrap_or(1)));
            let destination = Destination { temporary: open.temporary, local_only, at };
            pending.push_back(Wanted { path, mapped, seen, destination });
        }
        in_time()?;
        let questions = questions(pending.len(), servers, unsure);
        Ok(Self { pending, questions, _slot: slot })
    }
}

/// Manual sessions may outlive this process. Only an explicit UNC path
/// keeps the same server name when the tab is eventually selected. Drive
/// letters must resolve to a direct local device, both now and at each read.
pub(crate) fn session_questions(s: &mut Session) -> io::Result<SessionQuestions> {
    session_questions_with(s, Drives::default())
}

fn session_questions_with(s: &mut Session, mut drives: Drives) -> io::Result<SessionQuestions> {
    let mut local = BTreeSet::new();
    let mut servers = BTreeSet::new();
    let mut restrictions = Vec::with_capacity(s.tabs.len());
    for entry in &s.tabs {
        let name = entry.path.as_deref().ok_or(io::ErrorKind::InvalidData)?;
        if !fast_protocol::is_path_accepted(name) || files::disk_path(Path::new(name))?.as_os_str() != name {
            return Err(io::Error::other("工作階段含有不支援的檔案路徑"));
        }
        // The file cannot grant consent or turn off local pinning.
        let local_only = !name.starts_with(r"\\");
        if local_only {
            if local.insert(name.as_bytes()[0].to_ascii_uppercase()) && drives.local_device(name).is_none() {
                return Err(io::Error::other("無法確認工作階段的磁碟位置。網路檔案請改用完整的 UNC 路徑"));
            }
        } else {
            let host = network::unc_host(name).unwrap_or_default();
            if !named_server(&host) {
                return Err(io::Error::other("無法確認工作階段的伺服器名稱"));
            }
            servers.insert(host);
        }
        restrictions.push(local_only);
    }
    // The entire session must be valid before changing even the first tab.
    for (entry, local_only) in s.tabs.iter_mut().zip(restrictions) {
        entry.local_only = local_only;
    }
    Ok(SessionQuestions { count: s.tabs.len(), servers, answered: 0 })
}

// Only validated entries reach the window. The list can shrink while a
// question is open, but an entry removed as a duplicate never comes back.
pub(crate) struct SessionQuestions {
    count: usize,
    servers: BTreeSet<String>,
    answered: usize,
}

impl SessionQuestions {
    pub(crate) fn next(&mut self, s: &Session) -> Option<String> {
        if self.count != s.tabs.len() {
            self.count = s.tabs.len();
            let needed: BTreeSet<_> = s.tabs.iter().filter_map(|e| network::unc_host(e.path.as_deref()?)).collect();
            self.servers.retain(|host| needed.contains(host));
        }
        let mut text = if self.answered == 0 { count_prompt(self.count) } else { String::new() };
        if self.servers.is_empty() {
            return (!text.is_empty()).then(|| {
                self.answered += 1;
                text + "是否開啟這批檔案？"
            });
        }
        let total = self.answered + self.servers.len().div_ceil(8);
        let names: Vec<_> = (0..8).map_while(|_| self.servers.pop_first()).collect();
        self.answered += 1;
        ask_servers(&mut text, &names, self.answered, total);
        Some(text)
    }
}

fn count_prompt(count: usize) -> String {
    if count > ASK_ABOVE {
        format!("要求一次開啟 {count} 個檔案，需要一些時間和記憶體。\n\n")
    } else {
        String::new()
    }
}

fn ask_servers(prompt: &mut String, names: &[String], page: usize, total: usize) {
    prompt.push_str("開啟下列位置時 Windows 可能自動傳送登入資訊。網路磁碟機會以完整的 UNC 路徑開啟。");
    for server in names {
        prompt.push('\n');
        prompt.push_str(server);
    }
    prompt.push_str(&format!("\n\n是否允許連線？（第 {page}／{total} 組，全部同意才會開啟）"));
}

fn questions(count: usize, servers: BTreeSet<String>, unsure: Vec<String>) -> VecDeque<String> {
    let mut prompt = count_prompt(count);
    let mut questions = VecDeque::new();
    if !servers.is_empty() {
        // A mapped drive can be disconnected. A name in a tab, even
        // one recently used, is not evidence of a current login.
        let servers: Vec<_> = servers.into_iter().collect();
        for (page, names) in servers.chunks(8).enumerate() {
            ask_servers(&mut prompt, names, page + 1, servers.len().div_ceil(8));
            questions.push_back(std::mem::take(&mut prompt));
        }
    }
    for (page, files) in unsure.chunks(8).enumerate() {
        prompt += "無法確認下列檔案實際在哪裡。開啟時 Windows 可能連到伺服器並自動傳送登入資訊。\n";
        prompt += &files.join("\n");
        prompt += &format!("\n\n是否繼續？（第 {}／{} 組，全部同意才會開啟可核對的檔案）", page + 1, unsure.len().div_ceil(8));
        questions.push_back(std::mem::take(&mut prompt));
    }
    if !prompt.is_empty() {
        questions.push_back(prompt + "是否開啟這批檔案？");
    }
    questions
}

#[test]
fn mixed_questions_keep_each_warning_and_every_name_on_the_right_page() {
    assert!(questions(ASK_ABOVE, BTreeSet::new(), Vec::new()).is_empty());
    let servers = (0..9).map(|n| format!("host{n}")).collect();
    let unsure = (0..9).map(|n| format!(r"X:\file{n}")).collect();
    let pages = questions(ASK_ABOVE + 1, servers, unsure);
    assert_eq!(pages.len(), 4);
    for (i, page) in pages.iter().enumerate() {
        assert_eq!(page.contains("要求一次開啟"), i == 0);
        assert_eq!(page.contains("UNC"), i < 2);
        assert_eq!(page.contains("無法確認下列檔案"), i >= 2);
        assert!(page.contains(&format!("第 {}／2 組", i % 2 + 1)));
        for n in 0..9 {
            assert_eq!(page.contains(&format!("host{n}")), i == n / 8);
            assert_eq!(page.contains(&format!(r"X:\file{n}")), i == 2 + n / 8);
        }
    }
}

#[test]
fn session_paths_need_direct_local_disks_or_explicit_servers() {
    use fastedit_core::session::Entry;
    let system = std::env::var("SystemDrive").unwrap();
    let entry = |path, local_only| Entry { path: Some(path), local_only, ..Entry::default() };
    let mut session = Session::default();
    session.tabs.push(entry(format!(r"{system}\file"), false));
    session.tabs.push(entry(r"\\Host\Share\file".into(), true));
    let mut pages = session_questions(&mut session).unwrap();
    assert!(pages.next(&session).unwrap().lines().any(|line| line == "host"));
    assert!(pages.next(&session).is_none());
    assert!(session.tabs[0].local_only && !session.tabs[1].local_only);
    if let Ok(drive) = std::env::var("FASTEDIT_TEST_DRIVE") {
        session.tabs.push(entry(format!("{drive}file"), false));
        assert!(session_questions(&mut session).is_err());
    }
}

#[test]
fn an_invalid_later_session_entry_leaves_all_restrictions_untouched() {
    use fastedit_core::session::Entry;
    for bad in [None, Some(r"C:\bad:stream"), Some(r"\\bad host\share\file")] {
        let session = Session {
            tabs: vec![
                Entry { path: Some(r"\\host\share\file".into()), local_only: true, ..Entry::default() },
                Entry { path: bad.map(str::to_owned), ..Entry::default() },
            ],
            ..Session::default()
        };
        let mut candidate = session.clone();
        assert!(session_questions(&mut candidate).is_err(), "{bad:?}");
        assert_eq!(candidate, session);
    }
}

#[test]
fn a_session_cannot_turn_a_substitution_or_mapping_into_a_direct_disk() {
    use fastedit_core::session::Entry;
    for target in [r"\??\C:\folder", r"\Device\Mup\host\share", r"\Device\Unknown"] {
        let mut drives = Drives::simulated(b'C', r"\Device\HarddiskVolume1");
        drives.set(b'X', target);
        let mut session = Session {
            tabs: vec![Entry { path: Some(r"X:\file".into()), ..Entry::default() }],
            ..Session::default()
        };
        assert!(session_questions_with(&mut session, drives).is_err(), "{target}");
        assert!(!session.tabs[0].local_only);
    }
}

#[test]
fn a_modal_during_dispatch_keeps_the_remaining_items_in_order() {
    use crate::instance::listener::Pending;
    use fast_protocol::{Action, FileRef, Place};

    let _one = crate::window::posted_alone();
    let mut app = App::new(Default::default(), 96.0).unwrap();
    let files = [r"\\host\share\one", r"\\host\share\two"].map(|name| Place {
        file: FileRef::new(name), line: None, column: None, page: None,
    });
    let action = Action::Open(Open { files: files.to_vec(), temporary: true });
    let Pending::Open(mut batch) = Pending::checked(action, Instant::now() + Duration::from_secs(4)).ok().unwrap() else {
        panic!("expected an open");
    };
    // A mapping that cannot be rechecked always fails before file I/O.
    assert_eq!(batch.questions.len(), 1);
    batch.questions.clear();
    for item in &mut batch.pending {
        item.seen = DriveCheck::Unavailable;
    }
    app.requests.push_back(batch);
    assert!(app.open_requests(None));
    assert!(app.requests_busy());
    assert_eq!(app.requests[0].pending.len(), 1);
    assert_eq!(app.requests[0].pending[0].path, Path::new(r"\\host\share\two"));
    assert!(!app.open_requests(None));
    app.modals.clear();
    assert!(!app.open_requests(None));
    assert!(app.requests.is_empty() && app.requests_busy() && app.tab().buf.is_blank());
    Permit::assert_empty();
}

impl Buffer {
    pub(crate) fn temporary_file(&self) -> bool {
        self.temporary || (self.path.is_none() && self.wanted().is_some() && self.destination.temporary)
    }
}

impl App {
    /// Do not end an IME composition or apply a late request to a tab
    /// in the middle of a close round.
    pub(crate) fn requests_busy(&self) -> bool {
        self.journal.starting()
            || self.quit
            || self.round.is_some()
            || !self.modals.is_empty()
            || self.tab().view.pending_edits()
    }

    /// One small slice per message.
    pub(crate) fn open_requests(&mut self, since_key: Option<Duration>) -> bool {
        if self.requests.is_empty() || since_key.is_some_and(|d| d < fastedit_core::timing::QUIET) || self.requests_busy() {
            return false;
        }
        let mut more = false;
        self.in_background(|a| more = a.open_slice());
        more
    }

    fn open_slice(&mut self) -> bool {
        let Some(mut batch) = self.requests.pop_front() else { return false };
        if let Some(text) = batch.questions.pop_front() {
            self.ask(self.id(), Ask::Requested(batch, text));
            return false;
        }
        let start = Instant::now();
        for _ in 0..8 {
            // A synchronous failure or tab switch can make the window busy.
            if self.requests_busy() {
                break;
            }
            let Some((checked, destination)) = batch.next_confirmed(Drives::default) else { break };
            match checked {
                Ok(path) => self.open_requested(path, destination),
                Err(path) => self.open_failed(plain(&path.to_string_lossy()), "磁碟對應已變更或無法確認，請重新開啟".into(), None),
            }
            if start.elapsed() >= Duration::from_millis(3) {
                break;
            }
        }
        if !batch.pending.is_empty() {
            self.requests.push_front(batch);
        }
        !self.requests.is_empty()
    }

    pub(crate) fn request_position(&mut self, i: usize, to: Option<(u64, u64)>) {
        let b = &mut self.tabs[i].buf;
        b.location_ticket += 1;
        b.location_origin = None;
        b.location_pending = None;
        b.destination.at = to;
        self.position_if_ready(i);
    }

    pub(crate) fn position_if_ready(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        let b = &mut tab.buf;
        // Without line counts yet, `lines_counted` comes back here.
        if b.parked.is_some()
            || b.wanted().is_some()
            || matches!(b.state, State::Loading | State::Incomplete)
        {
            return;
        }
        let Some((line, column)) = b.destination.at else { return };
        // Observe the revision and the view *before* waiting for counts.
        // Scrolling and some edits do not go through App::push.
        let here = (b.doc.revision(), tab.view.top, tab.view.caret, tab.view.anchor);
        if *b.location_origin.get_or_insert(here) != here || tab.view.comp.is_some() || !tab.view.queue.is_empty() {
            b.destination.at = None;
            b.location_pending = None;
            b.location_origin = None;
            return;
        }
        if b.doc.snapshot().newlines().is_none() {
            return;
        }
        let Some(path) = b.path.clone() else { return };
        let (id, ticket, start) = (tab.id, b.location_ticket, b.start);
        let pending = (ticket, b.token, b.doc.revision());
        if b.location_pending == Some(pending) {
            return;
        }
        b.location_pending = Some(pending);
        // A late edit still needs the callback to retire its own pending ticket.
        let version = Version::Content(b.token);
        let (snap, cancel) = (b.doc.snapshot().clone(), b.cancel.clone());
        let old = (tab.view.top, tab.view.caret, tab.view.anchor);
        let job = background::scan_job(&path, id, snap.len() > SMALL_FILE, move || {
            let encoding = snap.enc;
            let result = location::position(&snap, start, line, column, &cancel);
            deliver(id, version, move |a, i| {
                let tab = &mut a.tabs[i];
                if ticket != tab.buf.location_ticket || tab.buf.location_pending != Some(pending) {
                    return;
                }
                tab.buf.location_pending = None;
                tab.buf.location_origin = None;
                // A parked tab invalidates the old version and will retry
                // this destination on reload. A current result consumes it.
                tab.buf.destination.at = None;
                let view = &mut tab.view;
                if tab.buf.doc.revision() != pending.2
                    || encoding != tab.buf.doc.snapshot().enc
                    || !view.queue.is_empty()
                    || view.comp.is_some()
                    || old != (view.top, view.caret, view.anchor)
                {
                    return;
                }
                if let Some(offset) = result {
                    view.caret = offset;
                    view.anchor = offset;
                    view.goal_x = None;
                    view.reveal = true;
                    tab.buf.doc.break_group();
                } else {
                    crate::diagnostics::failure(crate::diagnostics::Stage::Position, None);
                    tab.buf.message = "無法讀取指定位置，已保留游標".into();
                }
            });
        });
        if let Err(e) = job {
            b.location_origin = None;
            b.location_pending = None;
            b.destination.at = None;
            crate::diagnostics::failure(crate::diagnostics::Stage::Position, e.raw_os_error());
            b.message = format!("無法定位至指定行列（{e}）");
        }
    }
}
