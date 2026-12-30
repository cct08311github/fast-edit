//! Exercise the normal command line's election without opening windows,
//! files or a session. Each contender is a fresh copy of this test binary.
use super::{direct, elect, Election, EDITOR};
use fast_protocol::{ask, Action, Answer, Code, Failed, FileRef, Files, Receiver, Request, Server};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

// The protocol reserves one name per user, session and integrity level.
// When testing the window queue as well, take pipe() before posted_alone().
#[path = "../../../tests/support/endpoint.rs"]
mod endpoint;
pub(super) use endpoint::acquire as pipe;
const COUNT: usize = 50;
const CONTENDER: &str = "FASTEDIT_TEST_CONTENDER";
const ARGS: [&str; 3] = ["--exact", "instance::launch::race::fifty_cold_starts", "--test-threads=1"];
const DEADLINE: Duration = Duration::from_secs(30);

fn name(index: usize) -> String {
    format!(r"C:\FastEdit-test\open-{index}.txt")
}

struct Inbox(Mutex<[usize; COUNT]>);

impl Inbox {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new([0; COUNT])))
    }
}

impl Receiver for Inbox {
    fn offers(&self, action: &str) -> bool {
        action == "open"
    }

    fn take(&self, request: Request, _caller: u32) -> Answer {
        let Action::Open(open) = request.action else { return Code::ACTION.into() };
        let [place] = open.files.as_slice() else { return Code::MALFORMED.into() };
        let Some(i) = (0..COUNT).find(|&i| place.file.path == name(i)) else { return Code::PATH.into() };
        self.0.lock().unwrap()[i] += 1;
        Code::TAKEN.into()
    }
}

// Only single-byte signals cross the private pipes. Stdout belongs to
// libtest. Losing the parent closes stdin, including at the owner's gate.
fn contender(index: usize) {
    assert!(std::env::args_os().skip(1).eq(ARGS));
    assert!(index < COUNT);
    let exe = std::env::current_exe().unwrap();
    let request = direct(&[name(index).into()]).unwrap();
    let inbox = Inbox::new();
    let gate = |expected| {
        let mut byte = [0];
        io::stdin().read_exact(&mut byte).unwrap();
        assert_eq!(byte, [expected]);
    };
    io::stderr().write_all(b"R").unwrap();
    gate(b'G');
    match elect(&exe, &request, inbox.clone()) {
        Election::Owner(server) => {
            io::stderr().write_all(b"O").unwrap();
            gate(b'D');
            drop(server);
            // The owner handles its own file locally. Every other file
            // must have reached this receiver exactly once.
            let mut expected = [1; COUNT];
            expected[index] = 0;
            assert_eq!(*inbox.0.lock().unwrap(), expected);
        }
        Election::Answer(answer) if answer.code == Code::TAKEN => io::stderr().write_all(b"A").unwrap(),
        _ => panic!("not elected or forwarded"),
    }
}

struct Contender(Child);

impl Drop for Contender {
    fn drop(&mut self) {
        // On a timeout or failed assertion, reap only the child we started.
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn collect(events: &mpsc::Receiver<(usize, io::Result<u8>)>) -> [u8; COUNT] {
    let end = Instant::now() + DEADLINE;
    let mut reports = [0; COUNT];
    for _ in 0..COUNT {
        let (i, byte) = events.recv_timeout(end.saturating_duration_since(Instant::now())).expect("contender timeout");
        let byte = byte.unwrap_or_else(|e| panic!("contender {i} failed to report: {e}"));
        assert_ne!(byte, 0);
        assert_eq!(reports[i], 0, "duplicate report from contender {i}");
        reports[i] = byte;
    }
    reports
}

#[test]
fn fifty_cold_starts() {
    if let Some(index) = std::env::var_os(CONTENDER) {
        return contender(index.to_str().unwrap().parse().unwrap());
    }
    let _pipe = pipe();
    let exe = std::env::current_exe().unwrap();
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        // Drop these handles before joining the readers even on failure.
        let mut children = Vec::with_capacity(COUNT);
        for index in 0..COUNT {
            let mut child = Contender(
                Command::new(&exe)
                    .args(ARGS)
                    .env(CONTENDER, index.to_string())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let mut output = child.0.stderr.take().unwrap();
            let tx = tx.clone();
            scope.spawn(move || {
                for _ in 0..2 {
                    let mut byte = [0];
                    let report = output.read_exact(&mut byte).map(|()| byte[0]);
                    let failed = report.is_err();
                    if tx.send((index, report)).is_err() || failed {
                        break;
                    }
                }
            });
            children.push(child);
        }
        drop(tx);
        assert_eq!(collect(&rx), [b'R'; COUNT]);
        for child in &mut children {
            child.0.stdin.as_mut().unwrap().write_all(b"G").unwrap();
        }
        let results = collect(&rx);
        assert_eq!(results.iter().filter(|&&r| r == b'O').count(), 1);
        assert_eq!(results.iter().filter(|&&r| r == b'A').count(), COUNT - 1);
        let owner = results.iter().position(|&r| r == b'O').unwrap();
        children[owner].0.stdin.take().unwrap().write_all(b"D").unwrap();
        let end = Instant::now() + DEADLINE;
        for (i, child) in children.iter_mut().enumerate() {
            while child.0.try_wait().unwrap().is_none() {
                assert!(Instant::now() < end, "contender {i} did not exit");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(child.0.wait().unwrap().success(), "contender {i} failed");
        }
    });
}

#[test]
fn another_program_image_gets_no_request() {
    let _pipe = pipe();
    let inbox = Inbox::new();
    let server = Server::start(EDITOR, inbox.clone()).unwrap();
    let request = direct(&[name(0).into()]).unwrap();
    // Compare two real images. Never execute the other program.
    let mut directory = [0u16; 512];
    // SAFETY: the wrapper passes the length of this writable slice.
    let length = unsafe { GetSystemDirectoryW(Some(&mut directory)) } as usize;
    assert!((1..directory.len()).contains(&length));
    let other = PathBuf::from(String::from_utf16(&directory[..length]).unwrap()).join("cmd.exe");
    assert!(other.is_file());
    assert!(matches!(ask(EDITOR, &other, &request), Err(Failed::NotAllowed(_))));
    assert!(matches!(elect(&other, &request, Inbox::new()), Election::NotSent));
    assert_eq!(ask(EDITOR, &std::env::current_exe().unwrap(), &request).unwrap().code, Code::TAKEN);
    drop(server);
    let mut expected = [0; COUNT];
    expected[0] = 1;
    assert_eq!(*inbox.0.lock().unwrap(), expected);
}

struct Slow {
    calls: AtomicUsize,
    finished: AtomicBool,
    release: Mutex<mpsc::Receiver<()>>,
    limit: Duration,
}

impl Slow {
    // Bind the sender after the server so a failed assertion also
    // disconnects the receiver before the server joins its threads.
    fn start(limit: Duration) -> (Server, mpsc::Sender<()>, Arc<Self>) {
        let (release, wait) = mpsc::channel();
        let slow = Arc::new(Self { calls: 0.into(), finished: false.into(), release: Mutex::new(wait), limit });
        let server = Server::start(EDITOR, slow.clone()).unwrap();
        (server, release, slow)
    }
}

impl Receiver for Slow {
    fn offers(&self, action: &str) -> bool {
        matches!(action, "status" | "open" | "show")
    }

    fn take(&self, _: Request, _: u32) -> Answer {
        self.calls.fetch_add(1, Ordering::Release);
        let _ = self.release.lock().unwrap().recv_timeout(self.limit);
        self.finished.store(true, Ordering::Release);
        Code::BUSY.into()
    }
}

#[test]
fn status_times_out_after_one_second_without_resending() {
    let _pipe = pipe();
    let (server, release, slow) = Slow::start(Duration::from_secs(4));
    let exe = std::env::current_exe().unwrap();
    let request = Request { id: "slow".into(), action: Action::Status(Files { files: vec![FileRef::new(name(0))] }) };
    let start = Instant::now();
    let result = elect(&exe, &request, Inbox::new());
    let elapsed = start.elapsed();
    drop(release);
    drop(server);
    assert!(matches!(result, Election::NoAnswer));
    // Allow scheduling jitter, but reject both the 2 s and 5 s deadlines.
    assert!((Duration::from_millis(900)..Duration::from_millis(1800)).contains(&elapsed), "{elapsed:?}");
    assert_eq!(slow.calls.load(Ordering::Acquire), 1);
}

fn input_reply(request: &Request, args: [&str; 3], marker: &str) -> Vec<u8> {
    std::thread::scope(|scope| {
        // On failure reap the child before the scope joins the pipe reader.
        let mut child = Contender(
            Command::new(std::env::current_exe().unwrap())
                .args(args)
                .env(marker, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        let reader = scope.spawn(move || {
            // Only this test subprocess prints a libtest heading. The
            // marker is separate from the binary length, which can contain zeros.
            let mut pipe = BufReader::new(stdout);
            let mut heading = Vec::new();
            (&mut pipe).take(4096).read_until(0, &mut heading).unwrap();
            assert_eq!(heading.last(), Some(&0));
            crate::instance::reply_frame::read(pipe).unwrap().expect("missing answer")
        });
        child.0.stdin.take().unwrap().write_all(&request.to_text().unwrap()).unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        while child.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "no answer to input");
            std::thread::sleep(Duration::from_millis(10));
        }
        let reply = reader.join().unwrap();
        assert!(reply.len() <= 4096, "oversized reply");
        assert!(child.0.wait().unwrap().success());
        reply
    })
}

#[test]
fn a_cold_input_installs_a_primary_and_acknowledges_one_post() {
    const CHILD: &str = "FASTEDIT_TEST_COLD_INPUT";
    const ARGS: [&str; 3] = [
        "--exact", "instance::launch::race::a_cold_input_installs_a_primary_and_acknowledges_one_post", "--test-threads=1",
    ];
    if std::env::var_os(CHILD).is_some() {
        assert!(std::env::args_os().skip(1).eq(ARGS));
        io::stdout().write_all(&[0]).unwrap();
        io::stdout().flush().unwrap();
        let start = super::input().unwrap().unwrap();
        assert!(start.primary());
        assert_eq!(crate::instance::Listener::queue_usage(), (1, 0, 0, 1));
        drop(start);
        std::process::exit(0);
    }
    let _pipe = pipe();
    let request = Request { id: "cold-show".into(), action: Action::Show {} };
    let reply = input_reply(&request, ARGS, CHILD);
    assert_eq!(Answer::read(&reply, &request.id).unwrap().code, Code::TAKEN);
}

#[test]
fn a_forwarded_input_without_an_answer_says_so_once() {
    const CHILD: &str = "FASTEDIT_TEST_SLOW_INPUT";
    const ARGS: [&str; 3] =
        ["--exact", "instance::launch::race::a_forwarded_input_without_an_answer_says_so_once", "--test-threads=1"];
    if std::env::var_os(CHILD).is_some() {
        assert!(std::env::args_os().skip(1).eq(ARGS));
        // Separate libtest's heading from the protocol stream. input()
        // takes both standard handles and leaves closing the pipe to the caller.
        io::stdout().write_all(&[0]).unwrap();
        io::stdout().flush().unwrap();
        std::process::exit(if matches!(super::input(), Err(0)) { 0 } else { 1 });
    }
    let _pipe = pipe();
    let open = direct(&[name(0).into()]).unwrap().action;
    for (id, action) in [("open-wait", open), ("show-wait", Action::Show {})] {
        let request = Request { id: id.into(), action };
        // The server's 30 s watchdog outlasts both the 14 s startup guard
        // and the parent's 15 s wait for the child.
        let (server, release, slow) = Slow::start(DEADLINE);
        let reply = input_reply(&request, ARGS, CHILD);
        // The caller must have timed out, not received the server's own BUSY.
        assert_eq!(slow.calls.load(Ordering::Acquire), 1);
        assert!(!slow.finished.load(Ordering::Acquire));
        drop(release);
        drop(server);
        assert_eq!(slow.calls.load(Ordering::Acquire), 1);
        assert!(slow.finished.load(Ordering::Acquire));
        let response = &reply[..];
        // Sent but not answered: not to be taken for refused.
        assert_eq!(Answer::read(response, &request.id).unwrap().code, Code::NO_ANSWER);
        let fields: serde_json::Value = serde_json::from_slice(response).unwrap();
        assert_eq!(fields["request_id"], request.id);
    }
}

/// Answers every request with one code, and counts them.
struct Says(Code, AtomicUsize);

impl Receiver for Says {
    fn offers(&self, _: &str) -> bool {
        true
    }

    fn take(&self, _: Request, _: u32) -> Answer {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.into()
    }
}

#[test]
fn unforwardable_batches_stay_together_in_an_independent_window() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let _pipe = pipe();
    let before = crate::files::APP_DATA_LOOKUPS.get();
    let wide: Vec<_> = name(1).encode_utf16().chain([0xd800]).collect();
    let check = || {
        for path in [
            PathBuf::from(OsString::from_wide(&wide)),
            r"\\?\C:\FastEdit-test\long.txt".into(),
            r"\\.\pipe\no".into(),
            r"C:\notes:stream".into(),
            r"C:\NUL.log".into(),
            r"\\share\IPC$\no".into(),
        ] {
            let files = vec![name(0).into(), path, name(2).into()];
            assert!(direct(&files).is_none());
            let start = super::ordinary(files.clone()).unwrap();
            assert!(!start.primary() && start.window_request.is_none());
            assert_eq!(start.files, files);
        }
    };
    check();
    let says = Arc::new(Says(Code::TAKEN, 0.into()));
    let _server = Server::start(EDITOR, says.clone()).unwrap();
    check();
    assert_eq!(says.1.load(Ordering::Relaxed), 0);
    assert_eq!(crate::files::APP_DATA_LOOKUPS.get(), before);
}

#[test]
fn ordinary_open_becomes_primary_or_forwards_a_valid_request_once() {
    let _pipe = pipe();
    let files = vec![PathBuf::from(name(0))];
    let owner = super::ordinary(files.clone()).unwrap();
    assert!(owner.primary());
    assert_eq!(owner.files, files);
    drop(owner);

    let says = Arc::new(Says(Code::TAKEN, 0.into()));
    let _server = Server::start(EDITOR, says.clone()).unwrap();
    assert!(super::ordinary(files).is_none());
    assert_eq!(says.1.load(Ordering::Relaxed), 1);

    // Each path is valid but the protocol cannot send this many at once.
    let many = vec![PathBuf::from(name(1)); 10_001];
    assert!(direct(&many).unwrap().to_text().is_err());
    let start = super::ordinary(many.clone()).unwrap();
    assert!(!start.primary() && start.window_request.is_none());
    assert_eq!(start.files, many);
    assert_eq!(says.1.load(Ordering::Relaxed), 1);
}

#[cfg(feature = "bench")]
mod bench {
    use super::*;

    #[test]
    fn measurements_neither_own_nor_contact_the_editor() {
        let _pipe = pipe();
        let check = || {
            let start = super::super::launch().unwrap();
            assert!(!start.primary() && start.files.is_empty() && start.window_request.is_none());
        };
        check();
        let says = Arc::new(Says(Code::TAKEN, 0.into()));
        let _server = Server::start(EDITOR, says.clone()).unwrap();
        check();
        assert_eq!(says.1.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn an_answer_of_no_answer_is_not_a_refusal_and_is_not_sent_again() {
    let _pipe = pipe();
    let says = Arc::new(Says(Code::NO_ANSWER, 0.into()));
    let server = Server::start(EDITOR, says.clone()).unwrap();
    let request = direct(&[name(0).into()]).unwrap();
    let outcome = elect(&std::env::current_exe().unwrap(), &request, Inbox::new());
    drop(server);
    assert!(matches!(outcome, Election::NoAnswer));
    assert_eq!(says.1.load(Ordering::Relaxed), 1);
}

#[test]
fn actions_of_other_tools_are_not_offered_through_the_pipe() {
    let _pipe = pipe();
    let server = Server::start(EDITOR, Arc::new(crate::instance::Listener)).unwrap();
    let exe = std::env::current_exe().unwrap();
    let status = Action::Status(Files { files: vec![FileRef::new(name(0))] });
    let moved = Action::Moved(fast_protocol::Moved { from: FileRef::new(name(1)), to: FileRef::new(name(2)) });
    for (id, action) in [
        ("status", status), ("move", moved), ("hide", Action::HideResults {}), ("note", Action::QuickNote {}),
    ] {
        assert_eq!(ask(EDITOR, &exe, &Request { id: id.into(), action }).unwrap().code, Code::ACTION);
    }
    drop(server);
}
