//! Exactly one primary window. Only the winner owns the session and the
//! server. If a request might have been delivered it is never sent again.
use super::{listener::{once, Pending}, status, Listener, ACTIONS};
use crate::{background, files, window};
use fast_protocol::{ask, Action, Answer, Code, Failed, FileRef, Incoming, Open, Place, Program, Receiver, Request, Server};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO};

const EDITOR: Program = Program::FastEdit;
// How long before the deadline the writing of "taken" must have begun.
const MARGIN: Duration = Duration::from_secs(1);
// How long the protocol waits for an answer to be written before it returns
// all the same, without saying which of the two happened.
const SEND: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct Start {
    pub files: Vec<PathBuf>,
    pub window_request: Option<crate::separate::Request>,
    // Keep the listener alive until after the window is gone.
    server: Option<Server>,
    // If the window closes immediately, still let the initial reply finish.
    initial_reply: Option<InitialReply>,
}

struct InitialReply {
    written: mpsc::Receiver<()>,
    until: Instant,
}

impl Drop for InitialReply {
    fn drop(&mut self) {
        let _ = self.written.recv_timeout(self.until.saturating_duration_since(Instant::now()));
    }
}

impl Start {
    pub fn primary(&self) -> bool {
        self.server.is_some()
    }
}

pub(super) enum Election {
    Owner(Server),
    Answer(Answer),
    Closing,
    NotSent,
    NoAnswer,
}

/// The pipe itself decides the winner, including simultaneous cold
/// starts. Both operations check the caller's elevation in fast-protocol.
pub(super) fn elect(file: &Path, request: &Request, receiver: Arc<dyn Receiver>) -> Election {
    contest(|| attempt(file, request, receiver.clone()))
}

fn attempt(file: &Path, request: &Request, receiver: Arc<dyn Receiver>) -> Option<Election> {
    match Server::start(EDITOR, receiver) {
        Ok(server) => Some(Election::Owner(server)),
        Err(_) => match ask(EDITOR, file, request) {
            // It may have been taken over: the same as no answer.
            Ok(answer) if answer.code == Code::NO_ANSWER => Some(Election::NoAnswer),
            // Only a positive refusal to take this open/show is safe to retry.
            Ok(answer) if matches!(request.action, Action::Open(_) | Action::Show {}) && Listener::closing(&answer) => {
                Some(Election::Closing)
            }
            Ok(answer) => Some(Election::Answer(answer)),
            Err(Failed::NoAnswer) => Some(Election::NoAnswer),
            // The other window has just gone. Nothing was sent.
            Err(Failed::NotRunning) => None,
            Err(Failed::NotAllowed(_) | Failed::Invalid(_) | Failed::NotSent(_)) => Some(Election::NotSent),
        },
    }
}

/// A vanished or explicitly closing pipe gets three attempts at most.
fn contest(mut attempt: impl FnMut() -> Option<Election>) -> Election {
    for left in (0..3).rev() {
        match attempt() {
            Some(Election::Closing) if left > 0 => {}
            Some(other) => return other,
            None => {}
        }
        if left > 0 {
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    Election::NotSent
}

fn direct(paths: &[PathBuf]) -> Option<Request> {
    let action = if paths.is_empty() {
        Action::Show {}
    } else {
        // Resolve relative names in this process's working directory.
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let p = std::path::absolute(path).ok()?;
            let name = p.to_str()?;
            if !fast_protocol::is_path_accepted(name) {
                return None;
            }
            files.push(Place { file: FileRef::new(name), line: None, column: None, page: None });
        }
        Action::Open(Open { files, temporary: false })
    };
    Some(Request { id: files::unique(), action })
}

fn ordinary(files: Vec<PathBuf>) -> Option<Start> {
    let independent = Start { files, ..Start::default() };
    // As with NotSent, keep the entire batch in an independent window.
    // Never repair a name for the pipe or send just the representable
    // files. The window sets its usual no-session warning.
    let Some(request) = direct(&independent.files) else { return Some(independent) };
    let Ok(file) = std::env::current_exe() else { return Some(independent) };
    after_election(independent, elect(&file, &request, Arc::new(Listener)), |text| {
        window::message(HWND::default(), text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
    })
}

fn after_election(independent: Start, election: Election, confirm: impl FnOnce(&str) -> bool) -> Option<Start> {
    match election {
        Election::Owner(server) => Some(Start { server: Some(server), ..independent }),
        Election::Answer(answer) if answer.code == Code::TAKEN => None,
        Election::NotSent => Some(independent),
        result => {
            let text = match result {
                Election::Closing => "另一個視窗正在關閉。要改用新視窗嗎？新視窗不記錄工作階段，沒有備份。".into(),
                Election::NoAnswer => "另一個視窗沒有回覆，可能已經開啟檔案。仍要開新視窗嗎？新視窗不記錄工作階段，沒有備份。".into(),
                Election::Answer(answer) => {
                    let why = match answer.code {
                        Code::PATH => "不支援這個檔案路徑或磁碟位置",
                        Code::BUSY => "它正忙，或等待中的要求太多",
                        _ => "它不接受這種要求",
                    };
                    format!("另一個視窗無法接受這個要求：{why}。要改用新視窗嗎？新視窗不記錄工作階段，沒有備份。")
                }
                _ => "無法交給另一個視窗。要改用新視窗嗎？".into(),
            };
            confirm(&text).then_some(independent)
        }
    }
}

/// Hand over the listener before it may tell any caller its work was
/// taken. An abandoned worker cannot start serving.
#[derive(Default)]
struct Startup {
    // Also used by the cold move immediately before its first rename.
    claimed: AtomicBool,
    state: Mutex<StartState>,
    receiver: Arc<Starting>,
}

#[derive(Default)]
enum StartState {
    #[default]
    Waiting,
    Window(Box<Start>),
    Settled,
}

impl Startup {
    fn install(&self, start: Start, by: Instant) -> bool {
        let start = Box::new(start);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*state, StartState::Waiting) || Instant::now() >= by {
            return false;
        }
        *state = StartState::Window(start);
        // No work may be accepted before the main thread owns the server.
        self.receiver.0.store(true, Ordering::Release);
        true
    }

    fn finish(&self) -> Option<Start> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *state, StartState::Settled) {
            StartState::Window(start) => Some(*start),
            _ => None,
        }
    }
}

/// Server::start can dispatch a request before it returns the server.
#[derive(Default)]
struct Starting(AtomicBool);

impl Receiver for Starting {
    fn offers(&self, action: &str) -> bool {
        Listener.offers(action)
    }

    fn take(&self, request: Request, caller: u32) -> Answer {
        if self.0.load(Ordering::Acquire) {
            Listener.take(request, caller)
        } else {
            Code::BUSY.into()
        }
    }
}

/// The time for reporting the initial request is bounded even for an
/// already claimed cold move. The lifetime of an established listener
/// is independent of the initial worker and its reply.
fn settle<R: FnOnce(&Answer) + Send + 'static>(
    ready: &mpsc::Receiver<(Answer, R)>,
    until: Instant,
    startup: &Startup,
) -> Result<Option<Start>, i32> {
    let ready = match ready.recv_timeout(until.saturating_duration_since(Instant::now())) {
        Ok(done) => Some(done),
        Err(_) if startup.claimed.swap(true, Ordering::SeqCst) => ready.recv_timeout(SEND).ok(),
        Err(_) => None,
    };
    let mut start = startup.finish();
    let told = match ready {
        Some((answer, reply)) => tell(answer, reply, until, start.as_mut()),
        None => Err(2),
    };
    if start.is_none() {
        told?;
    }
    Ok(start)
}

/// Begin "taken" only with time to spare and wait up to the deadline. Sending
/// can take up to `SEND` even when less time remains, so it has its own thread.
/// `Reply::send` returns () on completion, write error and timeout alike.
/// A late start cannot report "taken", but must still tell the caller
/// that the outcome is uncertain. Callers check the complete reply.
fn tell<R: FnOnce(&Answer) + Send + 'static>(
    answer: Answer, reply: R, until: Instant, window: Option<&mut Start>,
) -> Result<(), i32> {
    let answer = if answer.code == Code::TAKEN && Instant::now() + MARGIN >= until {
        Code::NO_ANSWER.into()
    } else {
        answer
    };
    let taken = answer.code == Code::TAKEN;
    let (done, written) = mpsc::sync_channel(1);
    // Set by whichever comes first: the writer beginning, or this thread giving up.
    let claimed = Arc::new(AtomicBool::new(false));
    let theirs = claimed.clone();
    background::spawn(move || {
        let from = Instant::now();
        if taken && (from + MARGIN >= until || theirs.swap(true, Ordering::SeqCst)) {
            reply(&Code::NO_ANSWER.into());
        } else {
            reply(&answer);
        }
        if !taken || from.elapsed() < SEND {
            let _ = done.send(());
        }
    })
    .map_err(|_| 2)?;
    // A refusal or uncertain result can still be given just after the deadline.
    let by = if taken { until } else { until.max(Instant::now() + Duration::from_secs(1)) };
    if let Some(window) = window {
        // Serving has already been handed over. A slow reader must not
        // delay dispatching that caller's work or the next caller's.
        window.initial_reply = Some(InitialReply { written, until: by.min(Instant::now() + SEND) });
        return Ok(());
    }
    if written.recv_timeout(by.saturating_duration_since(Instant::now())).is_err() {
        claimed.store(true, Ordering::SeqCst);
        // It may have finished just now.
        written.try_recv().map_err(|_| 2)?;
    }
    Ok(())
}

/// Once the protocol hands us an input, losing the handoff channel or
/// failing to start the writer must not silently discard its only reply.
fn input_reply_once<F: FnOnce(&Answer)>(send: F) -> impl FnOnce(&Answer) {
    struct Unsent<F: FnOnce(&Answer)>(Option<F>);
    impl<F: FnOnce(&Answer)> Drop for Unsent<F> {
        fn drop(&mut self) {
            if let Some(send) = self.0.take() {
                send(&Code::NO_ANSWER.into());
            }
        }
    }
    let mut unsent = Unsent(Some(send));
    move |answer| {
        if let Some(send) = unsent.0.take() {
            send(answer);
        }
    }
}

/// The protocol bounds reading, passing on and replying one by one. This
/// bounds them together with the checks of a cold start.
fn input() -> Result<Option<Start>, i32> {
    let until = Instant::now() + Duration::from_secs(14);
    let (tx, rx) = mpsc::sync_channel(1);
    let (done, ended) = mpsc::sync_channel(1);
    let serving = Arc::new(Startup::default());
    let theirs = serving.clone();
    background::spawn(move || match fast_protocol::from_input(EDITOR, |name| ACTIONS.contains(&name)) {
        Incoming::Done(code) => {
            let _ = done.send(code);
        }
        Incoming::Mine(request, reply) => {
            let send = input_reply_once(move |answer| reply.send(answer));
            let answer = prepare(request, until, &theirs);
            let _ = tx.send((answer, send));
        }
    })
    .map_err(|_| 2)?;
    // Without a request of our own the sender of it is dropped, and the exit
    // code of the pass-on arrives on the other channel.
    settle(&rx, until, &serving).map_err(|code| ended.try_recv().unwrap_or(code))
}

fn prepare(request: Request, until: Instant, startup: &Startup) -> Answer {
    prepare_with(request, until, startup, Pending::enqueue)
}

fn prepare_with(request: Request, until: Instant, startup: &Startup, enqueue: impl FnOnce(Pending) -> Answer) -> Answer {
    // Registered before the pipe is served: the sender may send it again there.
    let id = request.id;
    let serving = &startup.claimed;
    // One MARGIN is for `settle`, the other for starting the listener.
    let by = until.checked_sub(2 * MARGIN).unwrap_or_else(Instant::now);
    match request.action {
        // No instance was available to ask. Never open a window or read
        // session files just to answer a status query.
        Action::Status(query) => status::Inventory::default().answer_partial(&query.files),
        action @ (Action::Moved(_) | Action::Open(_) | Action::Show {}) => {
            let by = if matches!(action, Action::Moved(_)) {
                by.min(Instant::now() + super::movement::WAIT)
            } else {
                by
            };
            once(Request { id, action }, by, |action| match action {
                Action::Moved(moved) => super::movement::cold(moved, by, serving),
                action => {
                    let pending = match Pending::checked(action, by) {
                        Ok(pending) => pending,
                        Err(code) => return code.into(),
                    };
                    // Race the abandonment of an unclaimed request.
                    if Instant::now() >= by || serving.swap(true, Ordering::SeqCst) {
                        return Code::BUSY.into();
                    }
                    let Ok(started) = Server::start(EDITOR, startup.receiver.clone()) else {
                        // Another start won the race. The shared API has already
                        // consumed the id. Do not create a second owner or resend.
                        return Code::BUSY.into();
                    };
                    let start = Start { server: Some(started), ..Start::default() };
                    if !startup.install(start, by) {
                        return Code::BUSY.into();
                    }
                    // Other callers may already be using this listener.
                    // A failed handoff refuses only the initial request.
                    enqueue(pending)
                }
            })
        }
        _ => Code::ACTION.into(),
    }
}

pub(crate) fn launch() -> Option<Start> {
    // Measurement commands and the user's instance must never meet.
    if cfg!(feature = "bench") {
        if std::env::args_os().nth(1).is_some_and(|a| a == "--new-window") {
            window::message(HWND::default(), crate::separate::BENCH, MB_ICONWARNING);
            return None;
        }
        return Some(Start::default());
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let flag = |name: &str| args.first().is_some_and(|a| a == name);
    if flag("--capabilities") {
        if args.len() != 1
            || writeln!(io::stdout().lock(), "{}", fast_protocol::capabilities(EDITOR, env!("CARGO_PKG_VERSION"), ACTIONS)).is_err()
        {
            std::process::exit(2);
        }
        return None;
    }
    if flag("--request") {
        if args.len() != 1 {
            std::process::exit(2);
        }
        return input().unwrap_or_else(|code| std::process::exit(code));
    }
    chosen(args)
}

fn file_args(args: Vec<std::ffi::OsString>, separate: bool) -> Vec<PathBuf> {
    let first = usize::from(separate);
    let skip = first + usize::from(args.get(first).is_some_and(|a| a == "--"));
    args.into_iter().skip(skip).map(PathBuf::from).collect()
}

fn chosen(args: Vec<std::ffi::OsString>) -> Option<Start> {
    let separate = args.first().is_some_and(|a| a == "--new-window");
    if separate && args.get(1).is_some_and(|a| a == crate::separate::FROM_TAB) {
        if args.len() != 2 {
            std::process::exit(2);
        }
        let request = crate::separate::receive().unwrap_or_else(|| std::process::exit(2));
        return Some(Start { window_request: Some(request), ..Start::default() });
    }
    let files = file_args(args, separate);
    if separate {
        Some(Start { files, ..Start::default() })
    } else {
        ordinary(files)
    }
}

#[cfg(test)]
mod race;

#[cfg(test)]
mod tests {
    use super::*;

    fn cold(request: Request, until: Instant, startup: &Startup) -> (Option<Start>, Answer) {
        let answer = prepare(request, until, startup);
        (startup.finish(), answer)
    }

    fn cold_now(action: Action) -> (Option<Start>, Answer) {
        cold(crate::instance::request(action), Instant::now() + Duration::from_secs(30), &Startup::default())
    }

    #[test]
    fn cold_status_never_looks_for_a_session_or_starts_a_window() {
        let files = [r"C:\sample", r"\\offline\share\other", r"C:\sample"]
            .map(FileRef::new)
            .to_vec();
        let before = files::APP_DATA_LOOKUPS.get();
        let (start, answer) = cold_now(Action::Status(fast_protocol::Files { files }));
        assert_eq!(files::APP_DATA_LOOKUPS.get(), before);
        assert!(start.is_none());
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(
            answer.result["states"],
            serde_json::json!(["unknown", "unknown", "unknown"])
        );
    }

    #[test]
    fn a_cold_request_is_checked_before_election_and_losing_does_not_post() {
        use super::super::listener::Permit;

        let _pipe = race::pipe();
        let _one = window::posted_alone();
        Permit::assert_empty();
        let (owner, answer) = cold_now(Action::Show {});
        assert_eq!(answer.code, Code::TAKEN);
        let owner = owner.unwrap();
        assert!(owner.primary());
        let open = |name| Action::Open(Open {
            files: vec![Place { file: FileRef::new(name), line: None, column: None, page: None }],
            temporary: true,
        });
        // Even with the pipe occupied, refuse an invalid path before
        // attempting to serve. Rejections must release their reservations.
        for _ in 0..64 {
            let (start, answer) = cold_now(open("relative.txt"));
            assert!(start.is_none());
            assert_eq!(answer.code, Code::PATH);
        }
        let (start, answer) = cold_now(open(r"C:\FastEdit-test\sample.txt"));
        assert!(start.is_none());
        assert_eq!(answer.code, Code::BUSY);
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        let (tx, rx) = mpsc::channel();
        window::post(move |_| tx.send(()).unwrap());
        window::run_posted(&mut app, |_| rx.try_recv().is_ok());
        assert!(app.front_requested && app.requests.is_empty());
        Permit::assert_empty();
        drop(owner);
        let (start, answer) = cold_now(open(r"C:\FastEdit-test\sample.txt"));
        assert_eq!(answer.code, Code::TAKEN);
        assert!(start.as_ref().is_some_and(Start::primary));
        app.front_requested = false;
        window::run_posted(&mut app, |a| !a.requests.is_empty());
        assert!(app.front_requested && app.requests.len() == 1);
        drop(app);
        Permit::assert_empty();
    }

    #[test]
    fn a_cold_start_too_late_to_answer_takes_nothing() {
        use super::super::listener::Permit;

        let _pipe = race::pipe();
        let _one = window::posted_alone();
        Permit::assert_empty();
        let open = Action::Open(Open {
            files: vec![Place { file: FileRef::new(r"C:\FastEdit-test\late.txt"), line: None, column: None, page: None }],
            temporary: true,
        });
        let moved = Action::Moved(fast_protocol::Moved {
            from: FileRef::new(r"C:\FastEdit-test\before"),
            to: FileRef::new(r"C:\FastEdit-test\after"),
        });
        for action in [Action::Show {}, open, moved] {
            let lookups = files::APP_DATA_LOOKUPS.get();
            // Still time to answer, but not to start serving first.
            let (start, answer) = cold(crate::instance::request(action), Instant::now() + MARGIN + MARGIN / 2, &Startup::default());
            assert_eq!(answer.code, Code::BUSY);
            assert!(start.is_none());
            assert_eq!(files::APP_DATA_LOOKUPS.get(), lookups);
            Permit::assert_empty();
        }
    }

    #[test]
    fn what_a_cold_start_took_is_not_done_again_through_the_pipe() {
        let _pipe = race::pipe();
        let _one = window::posted_alone();
        let request = crate::instance::request(Action::Show {});
        let (owner, answer) = cold(request.clone(), Instant::now() + Duration::from_secs(30), &Startup::default());
        assert_eq!(answer.code, Code::TAKEN);
        assert!(owner.is_some());
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        window::run_posted(&mut app, |a| a.front_requested);
        app.front_requested = false;
        let exe = std::env::current_exe().unwrap();
        assert_eq!(ask(EDITOR, &exe, &request).unwrap().code, Code::TAKEN);
        let (tx, rx) = mpsc::channel();
        window::post(move |_| tx.send(()).unwrap());
        window::run_posted(&mut app, |_| rx.try_recv().is_ok());
        assert!(!app.front_requested);
        drop(owner);
    }

    #[test]
    fn a_refusal_after_install_cannot_acknowledge_the_job_or_take_back_the_listener() {
        use super::super::listener::{Permit, Reopen};

        let _pipe = race::pipe();
        let _one = window::posted_alone();
        let startup = Startup::default();
        let request = crate::instance::request(Action::Show {});
        let until = Instant::now() + Duration::from_secs(30);
        let answer = prepare_with(request.clone(), until, &startup, |pending| {
            assert!(startup.receiver.0.load(Ordering::Acquire));
            let _reopen = Reopen;
            Listener::stop();
            pending.enqueue()
        });
        assert_eq!(answer.code, Code::BUSY);
        Permit::assert_empty();
        let (tx, rx) = mpsc::sync_channel(1);
        let (said, heard) = mpsc::channel();
        tx.send((answer, move |a: &Answer| said.send(a.code).unwrap())).unwrap();
        let start = settle(&rx, until, &startup).unwrap().unwrap();
        assert!(start.primary());
        assert_eq!(heard.recv_timeout(SEND), Ok(Code::BUSY));
        let exe = std::env::current_exe().unwrap();
        assert_eq!(ask(EDITOR, &exe, &request).unwrap().code, Code::TAKEN);
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        window::run_posted(&mut app, |a| a.front_requested);
        Permit::assert_empty();
    }

    #[test]
    fn a_pipe_repeat_during_cold_handoff_waits_for_the_first_post() {
        use super::super::listener::Permit;

        let _pipe = race::pipe();
        let _one = window::posted_alone();
        let startup = Startup::default();
        let request = crate::instance::request(Action::Show {});
        let until = Instant::now() + Duration::from_secs(30);
        let mut repeat = None;
        let answer = prepare_with(request.clone(), until, &startup, |pending| {
            let copy = request.clone();
            let exe = std::env::current_exe().unwrap();
            let worker = std::thread::spawn(move || ask(EDITOR, &exe, &copy).unwrap());
            while !Listener::repeat_waiting(&request.id) {
                assert!(!worker.is_finished() && Instant::now() < until);
                std::thread::yield_now();
            }
            repeat = Some(worker);
            pending.enqueue()
        });
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(repeat.unwrap().join().unwrap(), answer);
        assert_eq!(Listener::queue_usage(), (1, 0, 0, 1));
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        window::run_posted(&mut app, |a| a.front_requested);
        Permit::assert_empty();
    }

    #[test]
    fn a_registered_listener_outlives_a_stalled_reply_worker() {
        use super::super::listener::Permit;
        let _pipe = race::pipe();
        let _one = window::posted_alone();
        Permit::assert_empty();
        let startup = Startup::default();
        let first = crate::instance::request(Action::Show {});
        let second = direct(&[PathBuf::from(r"C:\FastEdit-test\registered.txt")]).unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        assert_eq!(prepare(first.clone(), until, &startup).code, Code::TAKEN);
        let exe = std::env::current_exe().unwrap();
        // Another caller already has its answer. Leave our worker's
        // result unsent through both waits, as if the worker were suspended.
        assert_eq!(ask(EDITOR, &exe, &second).unwrap().code, Code::TAKEN);
        let (_tx, rx) = mpsc::sync_channel::<(Answer, fn(&Answer))>(1);
        let owner = settle(&rx, Instant::now(), &startup).unwrap().unwrap();
        assert!(owner.primary());
        for repeated in [&first, &second] {
            assert_eq!(ask(EDITOR, &exe, repeated).unwrap().code, Code::TAKEN);
        }
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        let (tx, rx) = mpsc::channel();
        window::post(move |_| tx.send(()).unwrap());
        window::run_posted(&mut app, |_| rx.try_recv().is_ok());
        assert!(app.front_requested && app.requests.len() == 1);
        drop(app);
        drop(owner);
        Permit::assert_empty();
    }

    #[test]
    fn a_withdrawn_start_cannot_accept_work_and_a_cold_writer_stays_bounded() {
        let waiting = Starting::default();
        let first = crate::instance::request(Action::Show {});
        assert_eq!(waiting.take(first, std::process::id()).code, Code::BUSY);
        let setup = Startup::default();
        setup.claimed.store(true, Ordering::SeqCst);
        let (_tx, rx) = mpsc::sync_channel::<(Answer, fn(&Answer))>(1);
        let before = Instant::now();
        assert_eq!(settle(&rx, before, &setup).map(|_| ()), Err(2));
        assert!(before.elapsed() < SEND + Duration::from_secs(2));
        assert!(!setup.install(Start::default(), Instant::now() + SEND));
        assert!(!setup.receiver.0.load(Ordering::Acquire));
    }

    #[test]
    fn only_a_proven_shutdown_retries_election() {
        let _pipe = race::pipe();
        let _one = window::posted_alone();
        let exe = std::env::current_exe().unwrap();
        let request = direct(&[PathBuf::from(r"C:\FastEdit-test\closing.txt")]).unwrap();
        let mut closing = Some(Server::start(EDITOR, Arc::new(Listener)).unwrap());
        Listener::stop();
        let _reset = super::super::listener::Reopen;
        let mut tries = 0;
        let result = contest(|| {
            tries += 1;
            let outcome = attempt(&exe, &request, Arc::new(Listener));
            if tries == 1 {
                assert!(matches!(outcome, Some(Election::Closing)));
                drop(closing.take());
                Listener::reopen();
            }
            outcome
        });
        assert!(matches!(result, Election::Owner(_)));
        assert_eq!(tries, 2);
        drop(result);
        let mut tries = 0;
        assert!(matches!(contest(|| { tries += 1; Some(Election::Closing) }), Election::Closing));
        assert_eq!(tries, 3);
        for outcome in [Code::BUSY, Code::TAKEN, Code::NO_ANSWER] {
            let mut attempts = 0;
            let result = contest(|| {
                attempts += 1;
                Some(Election::Answer(outcome.into()))
            });
            assert_eq!(attempts, 1);
            assert!(matches!(result, Election::Answer(a) if a.code == outcome));
        }
    }

    #[test]
    fn a_vanished_pipe_is_tried_for_again_but_not_forever() {
        let mut attempts = 0;
        let mut after = |gone: u32| {
            let mut left = gone;
            attempts = 0;
            let outcome = contest(|| {
                attempts += 1;
                match left.checked_sub(1) {
                    Some(n) => {
                        left = n;
                        None
                    }
                    None => Some(Election::NoAnswer),
                }
            });
            (matches!(outcome, Election::NoAnswer), attempts)
        };
        assert_eq!(after(2), (true, 3));
        assert_eq!(after(3), (false, 3));
    }

    #[test]
    fn nothing_is_reported_as_taken_after_the_deadline() {
        let run = |code: Code, until| {
            let (tx, rx) = mpsc::sync_channel(1);
            let (said, heard) = mpsc::channel();
            tx.send((code.into(), move |a: &Answer| said.send(a.code).unwrap())).unwrap();
            (settle(&rx, until, &Startup::default()).map(|_| ()), heard.try_iter().next())
        };
        let soon = Instant::now() + Duration::from_secs(30);
        assert_eq!(run(Code::TAKEN, soon), (Ok(()), Some(Code::TAKEN)));
        assert_eq!(run(Code::TAKEN, Instant::now()), (Ok(()), Some(Code::NO_ANSWER)));
        assert_eq!(run(Code::BUSY, Instant::now()), (Ok(()), Some(Code::BUSY)));
    }

    #[test]
    fn a_caller_that_does_not_read_is_not_waited_for_past_the_deadline() {
        for code in [Code::TAKEN, Code::BUSY] {
            let (tx, rx) = mpsc::sync_channel(1);
            let (release, held) = mpsc::channel::<()>();
            let (entered, started) = mpsc::channel();
            tx.send((code.into(), move |answer: &Answer| {
                entered.send(answer.code).unwrap();
                let _ = held.recv();
            })).unwrap();
            let from = Instant::now();
            // Long enough for "taken" to be begun.
            assert_eq!(settle(&rx, from + MARGIN + Duration::from_millis(300), &Startup::default()).map(|_| ()), Err(2));
            assert!(from.elapsed() < Duration::from_secs(10));
            assert_eq!(started.try_recv(), Ok(code));
            drop(release);
        }
    }

    #[test]
    fn a_reply_that_gave_up_is_not_counted_as_taken() {
        let (tx, rx) = mpsc::sync_channel(1);
        // As the protocol does when nobody reads: returns after its limit.
        tx.send((Code::TAKEN.into(), |_: &Answer| std::thread::sleep(SEND))).unwrap();
        assert_eq!(settle(&rx, Instant::now() + Duration::from_secs(30), &Startup::default()).map(|_| ()), Err(2));
    }

    #[test]
    fn taken_is_begun_with_time_to_spare_and_may_then_finish_after_that() {
        let run = |left: Duration, takes: Duration| {
            let (tx, rx) = mpsc::sync_channel(1);
            let (said, heard) = mpsc::channel();
            tx.send((Code::TAKEN.into(), move |a: &Answer| {
                std::thread::sleep(takes);
                said.send(a.code).unwrap();
            }))
            .unwrap();
            (settle(&rx, Instant::now() + left, &Startup::default()).map(|_| ()), heard.try_iter().next())
        };
        // Begun at once, it returns after the last moment it could have begun.
        let takes = Duration::from_millis(1500);
        assert_eq!(run(MARGIN + Duration::from_secs(1), takes), (Ok(()), Some(Code::TAKEN)));
        // Too late to begin, though the deadline has not passed.
        assert_eq!(run(MARGIN / 2, Duration::ZERO), (Ok(()), Some(Code::NO_ANSWER)));
    }

    #[test]
    fn an_abandoned_input_still_gets_exactly_one_uncertain_answer() {
        for dropped in [false, true] {
            let (said, heard) = mpsc::channel();
            let reply = input_reply_once(move |a| said.send(a.code).unwrap());
            if dropped {
                // The receiving thread left before the answer was ready.
                drop(reply);
            } else {
                reply(&Code::TAKEN.into());
            }
            let expected = if dropped { Code::NO_ANSWER } else { Code::TAKEN };
            assert_eq!(heard.try_iter().collect::<Vec<_>>(), vec![expected]);
        }
        let (said, heard) = mpsc::channel();
        let reply = input_reply_once(move |a| said.send(a.code).unwrap());
        crate::resources::starved(|| {
            assert_eq!(tell(Code::TAKEN.into(), reply, Instant::now() + SEND, None), Err(2));
        });
        assert_eq!(heard.try_iter().collect::<Vec<_>>(), vec![Code::NO_ANSWER]);
    }

    #[test]
    fn a_failed_test_restores_the_background_thread_setting() {
        let before = background::FAIL.get();
        let undo = std::panic::catch_unwind(|| {
            crate::resources::starved(|| {
                assert!(background::FAIL.get());
                panic!("simulated assertion failure");
            });
        });
        assert_eq!(undo.unwrap_err().downcast_ref::<&str>(), Some(&"simulated assertion failure"));
        assert_eq!(background::FAIL.get(), before);
    }

    #[test]
    fn an_installed_window_can_run_before_its_caller_reads_the_reply() {
        let (tx, rx) = mpsc::sync_channel(1);
        let (release, held) = mpsc::channel();
        let (said, heard) = mpsc::channel();
        let setup = Startup::default();
        let until = Instant::now() + Duration::from_secs(30);
        assert!(setup.install(Start::default(), until));
        tx.send((Code::TAKEN.into(), move |a: &Answer| {
            let released = held.recv_timeout(SEND).is_ok();
            said.send((a.code, released)).unwrap();
        })).unwrap();
        let window = settle(&rx, until, &setup).unwrap().unwrap();
        release.send(()).unwrap();
        drop(window);
        assert_eq!(heard.try_recv(), Ok((Code::TAKEN, true)));
    }

    #[test]
    fn a_window_that_serves_opens_whatever_becomes_of_the_reply() {
        let run = |left: Duration, reply: Box<dyn FnOnce(&Answer) + Send>| {
            let (tx, rx) = mpsc::sync_channel(1);
            let setup = Startup::default();
            assert!(setup.install(Start::default(), Instant::now() + SEND));
            assert!(setup.receiver.0.load(Ordering::Acquire));
            tx.send((Code::TAKEN.into(), reply)).unwrap();
            settle(&rx, Instant::now() + left, &setup).map(|s| s.is_some())
        };
        // Sent too slowly to count.
        assert_eq!(run(Duration::from_secs(30), Box::new(|_| std::thread::sleep(SEND))), Ok(true));
        // Too late for "taken". The caller must still receive an answer.
        let (said, heard) = mpsc::channel();
        assert_eq!(run(MARGIN / 2, Box::new(move |a| said.send(a.code).unwrap())), Ok(true));
        assert_eq!(heard.recv_timeout(SEND), Ok(Code::NO_ANSWER));
        // Never read.
        let (release, held) = mpsc::channel::<()>();
        assert_eq!(run(MARGIN + Duration::from_millis(300), Box::new(move |_| { let _ = held.recv(); })), Ok(true));
        drop(release);
        // No thread to send it with.
        crate::resources::starved(|| {
            assert_eq!(run(Duration::from_secs(30), Box::new(|_| {})), Ok(true));
        });
    }

    #[test]
    fn no_listener_is_started_after_the_wait_for_it_was_given_up() {
        use super::super::listener::Permit;

        let _pipe = race::pipe();
        let _one = window::posted_alone();
        Permit::assert_empty();
        let serving = Startup::default();
        let (_tx, rx) = mpsc::sync_channel::<(Answer, fn(&Answer))>(1);
        assert_eq!(settle(&rx, Instant::now(), &serving).map(|_| ()), Err(2));
        let until = Instant::now() + Duration::from_secs(30);
        let (start, answer) = cold(crate::instance::request(Action::Show {}), until, &serving);
        assert_eq!(answer.code, Code::BUSY);
        assert!(start.is_none());
        Permit::assert_empty();
    }

    #[test]
    fn a_listener_being_started_at_the_deadline_is_waited_for() {
        for (start, code) in [(true, Code::TAKEN), (false, Code::BUSY)] {
            let (tx, rx) = mpsc::sync_channel(1);
            let serving = Arc::new(Startup::default());
            serving.claimed.store(true, Ordering::SeqCst);
            let worker = serving.clone();
            let late = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                if start {
                    assert!(worker.install(Start::default(), Instant::now() + SEND));
                }
                tx.send((code.into(), |_: &Answer| {})).unwrap();
            });
            assert_eq!(settle(&rx, Instant::now(), &serving).map(|s| s.is_some()), Ok(start));
            late.join().unwrap();
        }
    }

    #[test]
    fn a_separator_keeps_flags_and_another_separator_as_file_names() {
        for name in [crate::separate::FROM_TAB, "--", "--request", "--new-window", "--capabilities", "file.txt"] {
            let start = chosen(vec!["--new-window".into(), "--".into(), name.into()]).unwrap();
            assert_eq!(start.files, [PathBuf::from(name)]);
            assert!(start.window_request.is_none() && !start.primary());
            assert_eq!(file_args(vec!["--".into(), name.into()], false), [PathBuf::from(name)]);
        }
        assert!(chosen(vec!["--new-window".into(), "--".into()]).unwrap().files.is_empty());
        let named = chosen(vec!["--new-window".into(), "a".into(), "--".into()]).unwrap();
        assert_eq!(named.files, [PathBuf::from("a"), PathBuf::from("--")]);
    }

    #[test]
    fn independent_windows_need_no_state_folder() {
        let before = files::APP_DATA_LOOKUPS.get();
        let first = chosen(vec!["--new-window".into(), r"C:\sample".into()]).unwrap();
        let second = chosen(vec!["--new-window".into()]).unwrap();
        assert!(!first.primary() && !second.primary());
        assert_eq!(first.files, [PathBuf::from(r"C:\sample")]);
        assert!(second.files.is_empty());
        assert_eq!(files::APP_DATA_LOOKUPS.get(), before);
    }

    #[test]
    fn simultaneous_cold_requests_only_queue_the_winners_file() {
        use super::super::listener::Permit;
        use crate::session::tests::Area;
        use std::sync::RwLock;

        let _pipe = race::pipe();
        let _one = window::posted_alone();
        Permit::assert_empty();
        let d = Area::new();
        let paths: Vec<_> = (0..8).map(|i| d.0.join(format!("cold-{i}.txt"))).collect();
        for (i, path) in paths.iter().enumerate() {
            std::fs::write(path, format!("owner-{i}")).unwrap();
        }
        let results = std::thread::scope(|s| {
            // Keep every successful Start alive until all decisions are
            // in. A failed thread creation must not strand a barrier.
            let gate = Arc::new(RwLock::new(()));
            let ready = gate.write().unwrap();
            let (arrive, waiting) = mpsc::channel();
            let jobs: Vec<_> = paths
                .iter()
                .map(|path| {
                    let mut request = direct(std::slice::from_ref(path)).unwrap();
                    let Action::Open(open) = &mut request.action else { panic!() };
                    open.temporary = true;
                    let gate = gate.clone();
                    let arrive = arrive.clone();
                    s.spawn(move || {
                        arrive.send(()).unwrap();
                        let _go = gate.read().unwrap();
                        cold(request, Instant::now() + Duration::from_secs(30), &Startup::default())
                    })
                })
                .collect();
            drop(arrive);
            for _ in &jobs {
                waiting.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            drop(ready);
            jobs.into_iter().map(|job| job.join().unwrap()).collect::<Vec<_>>()
        });
        let mut winner = None;
        for (i, (start, answer)) in results.iter().enumerate() {
            if let Some(owner) = start {
                assert!(owner.primary() && winner.replace(i).is_none());
                assert_eq!(answer.code, Code::TAKEN);
            } else {
                assert_eq!(answer.code, Code::BUSY);
            }
        }
        let winner = winner.unwrap();
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        let (tx, rx) = mpsc::channel();
        window::post(move |_| tx.send(()).unwrap());
        window::run_posted(&mut app, |_| rx.try_recv().is_ok());
        assert!(app.front_requested && app.requests.len() == 1);
        assert!(!app.open_requests(None));
        assert!(app.requests.is_empty() && app.modals.is_empty());
        Permit::assert_empty();
        window::run_posted(&mut app, |a| a.tab().buf.path.is_some() && a.tab().buf.state == crate::tab::State::Ready);
        crate::watch::unwatch(app.id());
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tab().buf.path.as_ref(), Some(&paths[winner]));
        assert!(app.tab().buf.temporary && app.tab().buf.local_only);
        let snap = app.tab().buf.doc.snapshot();
        assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), format!("owner-{winner}").as_bytes());
        drop(results);
        Permit::assert_empty();
    }

    #[test]
    fn only_explicit_consent_opens_an_independent_window_after_an_uncertain_reply_or_refusal() {
        let files = vec![PathBuf::from(r"C:\FastEdit-test\sample.txt")];
        let start = || Start { files: files.clone(), ..Start::default() };
        for allow in [false, true] {
            for (result, reason) in [
                (Election::Closing, "正在關閉"),
                (Election::NoAnswer, "可能已經開啟"),
                (Election::Answer(Code::PATH.into()), "檔案路徑"),
                (Election::Answer(Code::BUSY.into()), "正忙"),
                (Election::Answer(Code::ACTION.into()), "不接受"),
            ] {
                let mut asked = false;
                let choice = after_election(start(), result, |text| {
                    assert!(text.contains(reason));
                    assert!(text.contains("沒有備份"));
                    asked = true;
                    allow
                });
                assert!(asked);
                assert_eq!(choice.is_some(), allow);
                if let Some(window) = choice {
                    assert!(!window.primary());
                    assert_eq!(window.files, files);
                }
            }
        }
        let independent = after_election(start(), Election::NotSent, |_| panic!("not sent")).unwrap();
        assert!(!independent.primary());
        assert_eq!(independent.files, files);
        assert!(after_election(start(), Election::Answer(Code::TAKEN.into()), |_| panic!("taken")).is_none());
    }

    #[test]
    fn forwarding_resolves_in_the_callers_directory_and_never_repairs_device_names() {
        assert!(matches!(direct(&[]).unwrap().action, Action::Show {}));
        let request = direct(&[PathBuf::from("example.txt")]).unwrap();
        assert_eq!(Request::read(&request.to_text().unwrap(), |s| ACTIONS.contains(&s)), Ok(request.clone()));
        let Action::Open(open) = request.action else { panic!() };
        assert!(Path::new(&open.files[0].file.path).is_absolute());
        for path in [r"\\.\pipe\no", r"C:\notes:stream", r"C:\NUL.log", r"\\share\IPC$\no"] {
            assert!(direct(&[path.into()]).is_none());
        }
    }
}
