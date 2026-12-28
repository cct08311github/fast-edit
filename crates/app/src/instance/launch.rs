//! Exactly one primary window. Only the winner owns the session and the
//! server. If a request might have been delivered it is never sent again.
use super::{listener::Pending, status, Listener, ACTIONS};
use crate::{background, files, window};
use fast_protocol::{ask, Action, Answer, Code, Failed, FileRef, Incoming, Open, Place, Program, Receiver, Request, Server};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO};

const EDITOR: Program = Program::FastEdit;

#[derive(Default)]
pub(crate) struct Start {
    pub files: Vec<PathBuf>,
    pub window_request: Option<crate::separate::Request>,
    // Keep the listener alive until after the window is gone.
    server: Option<Server>,
}

impl Start {
    pub fn primary(&self) -> bool {
        self.server.is_some()
    }
}

pub(super) enum Election {
    Owner(Server),
    Answer(Answer),
    NotSent,
    NoAnswer,
}

/// The pipe itself decides the winner, including simultaneous cold
/// starts. Both operations check the caller's elevation in fast-protocol.
pub(super) fn elect(file: &Path, request: &Request, receiver: Arc<dyn Receiver>) -> Election {
    match Server::start(EDITOR, receiver) {
        Ok(server) => Election::Owner(server),
        Err(_) => match ask(EDITOR, file, request) {
            Ok(answer) => Election::Answer(answer),
            Err(Failed::NoAnswer) => Election::NoAnswer,
            Err(_) => Election::NotSent,
        },
    }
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
    let Some(request) = direct(&independent.files) else { return Some(independent) };
    let Ok(file) = std::env::current_exe() else { return Some(independent) };
    match elect(&file, &request, Arc::new(Listener)) {
        Election::Owner(server) => Some(Start { server: Some(server), ..independent }),
        Election::Answer(answer) if answer.code == Code::TAKEN => None,
        Election::NotSent => Some(independent),
        result => {
            let text = if matches!(result, Election::NoAnswer) {
                "另一個視窗沒有回覆，可能已經開啟檔案。仍要開新視窗嗎？"
            } else {
                "另一個視窗無法接受這個要求。要改用新視窗嗎？"
            };
            (window::message(HWND::default(), text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES).then_some(independent)
        }
    }
}

/// The protocol receiver reads only stdin pipes. Keep a caller that
/// never closes its input or reads stdout from hanging the program.
fn input() -> Result<Option<Start>, i32> {
    let (tx, rx) = mpsc::sync_channel(1);
    background::spawn(move || {
        let result = match fast_protocol::from_input(EDITOR, |name| ACTIONS.contains(&name)) {
            Incoming::Done(code) => Err(code),
            Incoming::Mine(action, reply) => {
                let (start, answer) = cold(action);
                reply.send(&answer);
                Ok(start)
            }
        };
        let _ = tx.send(result);
    })
    .map_err(|_| 2)?;
    rx.recv_timeout(Duration::from_secs(14)).unwrap_or(Err(2))
}

fn cold(action: Action) -> (Option<Start>, Answer) {
    match action {
        // No instance was available to ask. Never open a window or read
        // session files just to answer a status query.
        Action::Status(query) => (None, status::Inventory::default().answer(&query.files)),
        Action::Moved(request) => (None, super::movement::cold(request)),
        Action::Open(_) | Action::Show {} => {
            let pending = match Pending::checked(action) {
                Ok(pending) => pending,
                Err(code) => return (None, code.into()),
            };
            let Ok(server) = Server::start(EDITOR, Arc::new(Listener)) else {
                // Another start won the race. The shared API has already
                // consumed the id. Do not create a second owner or resend.
                return (None, Code::BUSY.into());
            };
            let answer = pending.enqueue();
            let start = (answer.code == Code::TAKEN).then_some(Start { server: Some(server), ..Start::default() });
            (start, answer)
        }
        _ => (None, Code::ACTION.into()),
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
    let separate = flag("--new-window");
    if separate && args.get(1).is_some_and(|a| a == crate::separate::FROM_TAB) {
        if args.len() != 2 {
            std::process::exit(2);
        }
        let request = crate::separate::receive().unwrap_or_else(|| std::process::exit(2));
        return Some(Start { window_request: Some(request), ..Start::default() });
    }
    let drop_first = separate || flag("--");
    let files = args.into_iter().skip(usize::from(drop_first)).map(PathBuf::from).collect();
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

    #[test]
    fn a_cold_request_is_checked_before_election_and_losing_does_not_post() {
        use super::super::listener::Permit;

        let _pipe = race::PIPE.lock().unwrap();
        let _one = window::posted_alone();
        Permit::assert_empty();
        let (owner, answer) = cold(Action::Show {});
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
            let (start, answer) = cold(open("relative.txt"));
            assert!(start.is_none());
            assert_eq!(answer.code, Code::PATH);
        }
        let (start, answer) = cold(open(r"C:\FastEdit-test\sample.txt"));
        assert!(start.is_none());
        assert_eq!(answer.code, Code::BUSY);
        let mut app = crate::app::App::new(HWND::default(), 96.0).unwrap();
        let (tx, rx) = mpsc::channel();
        window::post(move |_| tx.send(()).unwrap());
        window::run_posted(&mut app, |_| rx.try_recv().is_ok());
        assert!(app.front_requested && app.requests.is_empty());
        Permit::assert_empty();
        drop(owner);
        let (start, answer) = cold(open(r"C:\FastEdit-test\sample.txt"));
        assert_eq!(answer.code, Code::TAKEN);
        assert!(start.as_ref().is_some_and(Start::primary));
        app.front_requested = false;
        window::run_posted(&mut app, |a| !a.requests.is_empty());
        assert!(app.front_requested && app.requests.len() == 1);
        drop(app);
        Permit::assert_empty();
    }

    #[test]
    fn simultaneous_cold_requests_only_queue_the_winners_file() {
        use super::super::listener::Permit;
        use crate::session::tests::Area;
        use std::sync::RwLock;

        let _pipe = race::PIPE.lock().unwrap();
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
                        cold(request.action)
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
