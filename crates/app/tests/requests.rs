//! Headless production switches. No request here reads a real session.
#![cfg(all(windows, not(feature = "bench")))]
mod support;
#[path = "../src/instance/reply_frame.rs"]
mod reply_frame;

use fast_protocol::{Answer, Code};
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[test]
fn unwinding_releases_only_the_owned_process_and_directory() {
    let kept = support::Workspace::new("cleanup");
    let mut path = None;
    let mut child = kept.command()
        .arg("--request")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = support::ChildGuard(&mut child);
        let owned = support::Workspace::new("cleanup");
        path = Some(owned.0.clone());
        std::fs::write(owned.0.join("sample"), b"test").unwrap();
        panic!("simulated assertion failure");
    }));
    let failure = result.unwrap_err();
    assert_eq!(failure.downcast_ref::<&str>(), Some(&"simulated assertion failure"));
    assert!(child.try_wait().unwrap().is_some());
    assert!(kept.0.is_dir());
    assert!(!path.unwrap().try_exists().unwrap());
}

fn invoke(arg: &str, input: Option<Vec<u8>>) -> (i32, Vec<u8>) {
    let workspace = support::Workspace::new("invoke");
    let mut command = workspace.command();
    command.arg(arg);
    run(command, input)
}

fn run(mut command: Command, input: Option<Vec<u8>>) -> (i32, Vec<u8>) {
    let request = command.get_args().next().is_some_and(|arg| arg == "--request");
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let guard = support::ChildGuard(&mut child);
    let writer = input.map(|data| {
        let mut pipe = guard.0.stdin.take().unwrap();
        std::thread::spawn(move || pipe.write_all(&data))
    });
    let reader = read_output(guard.0, request);
    let status = wait_for_exit(guard.0);
    drop(guard);
    let wrote = writer.map(|thread| thread.join());
    let output = reader.join();
    let code = exit_code(status);
    if let Some(wrote) = wrote {
        wrote.unwrap().unwrap();
    }
    (code, output.unwrap())
}

fn read_output(child: &mut Child, request: bool) -> std::thread::JoinHandle<Vec<u8>> {
    let pipe = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        if request {
            return reply_frame::read(pipe).expect("invalid reply frame").unwrap_or_default();
        }
        // Capabilities and the endpoint test helper print unframed text.
        let mut output = Vec::new();
        pipe.take(fast_protocol::MOST as u64 + 1)
            .read_to_end(&mut output)
            .unwrap();
        output
    })
}

fn wait_for_exit(child: &mut Child) -> Option<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if start.elapsed() > Duration::from_secs(15) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exit_code(status: Option<ExitStatus>) -> i32 {
    status
        .expect("request did not end within the protocol deadline")
        .code()
        .expect("missing exit code")
}

#[test]
fn a_caller_that_keeps_stdin_open_cannot_block_startup_indefinitely() {
    let workspace = support::Workspace::new("partial");
    let mut child = workspace.command()
        .arg("--request")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Keep our end of the pipe out of Child::wait, which closes stdin.
    let guard = support::ChildGuard(&mut child);
    let mut input = guard.0.stdin.take().unwrap();
    let reader = read_output(guard.0, true);
    let wrote = input.write_all(b"{");
    let status = wait_for_exit(guard.0);
    drop(guard);
    drop(input);
    let output = reader.join();
    assert_eq!(exit_code(status), 2);
    wrote.unwrap();
    let output = output.unwrap();
    assert!(
        output.is_empty(),
        "unexpected reply length {}",
        output.len()
    );
}

fn reply(input: &[u8], id: &str) -> Answer {
    let (exit, output) = invoke("--request", Some(input.to_vec()));
    assert_eq!(exit, 0);
    let answer =
        Answer::read(&output, id).expect("the response must be complete and for this request");
    // Answer::read also accepts an empty ID on errors. The executable
    // must echo an ID it could read, including on unsupported actions.
    let fields: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(fields["request_id"], id);
    answer
}

#[test]
fn headless_switches_reject_extra_arguments_without_a_reply() {
    for flag in ["--capabilities", "--request"] {
        let workspace = support::Workspace::new("extra");
        let mut command = workspace.command();
        command.args([flag, "extra"]);
        // A closed, empty pipe would otherwise get a malformed request reply.
        let (exit, output) = run(command, Some(Vec::new()));
        assert_eq!(exit, 2, "{flag}");
        assert!(output.is_empty(), "{flag}");
    }
}

#[test]
fn a_failed_endpoint_test_does_not_poison_the_next_one() {
    let failure = std::panic::catch_unwind(|| {
        let _serial = support::endpoint::acquire();
        panic!("synthetic test failure");
    });
    assert_eq!(failure.unwrap_err().downcast_ref::<&str>(), Some(&"synthetic test failure"));
    let _cold = support::cold();
}

#[test]
fn a_local_contender_honours_the_same_deadline() {
    let owner = support::endpoint::acquire();
    let (tx, rx) = std::sync::mpsc::channel();
    let contender = std::thread::spawn(move || {
        let start = Instant::now();
        let failed = support::endpoint::acquire_for(25).is_none();
        let _ = tx.send((failed, start.elapsed()));
    });
    let result = rx.recv_timeout(Duration::from_secs(5));
    drop(owner);
    contender.join().unwrap();
    let (failed, elapsed) = result.expect("the process-local lock waited for the owner");
    assert!(failed);
    assert!(elapsed >= Duration::from_millis(25));
}

#[test]
fn endpoint_access_is_exclusive_across_test_processes() {
    const ARGS: [&str; 4] = [
        "--exact", "endpoint_access_is_exclusive_across_test_processes", "--test-threads=1", "--nocapture",
    ];
    const PROBE: &str = "FASTEDIT_TEST_MUTEX_PROBE";
    const OK: &str = "another test owns the endpoint";
    if std::env::var_os(PROBE).is_some() {
        assert!(std::env::args_os().skip(1).eq(ARGS));
        assert!(support::endpoint::acquire_for(0).is_none());
        println!("{OK}");
        return;
    }
    let _guard = support::endpoint::acquire();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(ARGS).env(PROBE, "1").stdout(Stdio::piped()).spawn().unwrap();
    let guard = support::ChildGuard(&mut child);
    let output = read_output(guard.0, false);
    let status = wait_for_exit(guard.0);
    drop(guard);
    assert_eq!(exit_code(status), 0);
    assert!(String::from_utf8_lossy(&output.join().unwrap()).contains(OK));
}

#[test]
fn an_existing_listener_prevents_a_cold_request_test() {
    let _serial = support::endpoint::acquire();
    let _running = support::reserve_endpoint().unwrap();
    assert!(support::reserve_endpoint().is_err());
}

#[test]
fn reports_only_implemented_actions_and_no_window_is_needed() {
    let _cold = support::cold();
    let (exit, output) = invoke("--capabilities", None);
    assert_eq!(exit, 0);
    let fields = serde_json::from_slice::<serde_json::Value>(&output).unwrap();
    assert_eq!(fields["program"], "FastEdit");
    assert_eq!(fields["version"], 1);
    assert_eq!(fields["program_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        fields["actions"],
        serde_json::json!(["open", "show"])
    );
    let answer = reply(br#"{"version":1,"request_id":"q1","action":"status","files":[{"path":"C:\\synthetic\\a"},{"path":"\\\\offline\\share\\b"}]}"#, "q1");
    assert_eq!(answer.code, Code::ACTION);
    assert!(answer.result.is_empty());
}

/// A paused action must not read, create or rewrite a saved session.
#[cfg(feature = "test-hooks")]
#[test]
fn cold_status_is_independent_of_any_saved_session() {
    let _cold = support::cold();
    let workspace = support::Workspace::new("status");
    let base = &workspace.0;
    let state = base.join(r"FastEdit\state");
    let status = || {
        let mut command = workspace.command();
        command.arg("--request");
        let ask = br#"{"version":1,"request_id":"q1","action":"status","files":[{"path":"C:\\synthetic\\a"}]}"#;
        let (exit, output) = run(command, Some(ask.to_vec()));
        assert_eq!(exit, 0);
        let answer = Answer::read(&output, "q1").unwrap();
        assert!(answer.result.is_empty());
        answer.code
    };
    assert_eq!(status(), Code::ACTION);
    assert!(!state.try_exists().unwrap());
    std::fs::create_dir_all(&state).unwrap();
    assert_eq!(status(), Code::ACTION);
    std::fs::write(state.join("session.0"), b"sample").unwrap();
    assert_eq!(status(), Code::ACTION);
    assert_eq!(std::fs::read(state.join("session.0")).unwrap(), b"sample");
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_cold_move_without_a_session_answers_without_creating_one() {
    let _cold = support::cold();
    let workspace = support::Workspace::new("move");
    let mut command = workspace.command();
    command.arg("--request");
    let data = serde_json::json!({
        "version": 1, "request_id": "cold-move", "action": "moved",
        "from": {"path": r"C:\synthetic\before"},
        "to": {"path": r"C:\synthetic\after"}
    });
    let (exit, output) = run(command, Some(serde_json::to_vec(&data).unwrap()));
    assert_eq!(exit, 0);
    let answer = Answer::read(&output, "cold-move").unwrap();
    assert_eq!(answer.code, Code::ACTION);
    assert!(answer.result.is_empty());
    assert!(!workspace.0.join("FastEdit").try_exists().unwrap());
}

#[test]
fn the_editor_rejects_actions_reserved_for_notes() {
    let _cold = support::cold();
    // These have no required fields. Becoming known to the shared
    // reader must not make either action available through FastEdit.
    for (action, id) in [("hide_results", "note-1"), ("quick_note", "note-2")] {
        let data = serde_json::json!({"version":1,"request_id":id,"action":action}).to_string();
        assert_eq!(reply(data.as_bytes(), id).code, Code::ACTION, "{action}");
    }
}

#[test]
fn the_real_program_rejects_malformed_oversize_and_unavailable_requests() {
    let _cold = support::cold();
    let (exit, output) = invoke("--request", None);
    assert_eq!(exit, 2);
    assert!(output.is_empty());
    assert_eq!(reply(b"", "").code, Code::MALFORMED);
    assert_eq!(
        reply(&vec![b' '; fast_protocol::MOST + 1], "").code,
        Code::TOO_LARGE
    );
    assert_eq!(
        reply(br#"{"version":1,"request_id":"q1","action":"table"}"#, "q1").code,
        Code::ACTION
    );
    assert_eq!(
        reply(br#"{"version":2,"request_id":"q1","action":"open"}"#, "q1").code,
        Code::VERSION
    );
    for name in [
        r"C:\con.txt",
        r"\\.\pipe\local",
        r"\\server\pipe\name",
        r"C:\test:extra",
        r"C:\a\..\b",
    ] {
        let data = serde_json::json!({"version":1,"request_id":"q1","action":"open","files":[{"path":name}]}).to_string();
        assert_eq!(reply(data.as_bytes(), "q1").code, Code::PATH);
    }
}
