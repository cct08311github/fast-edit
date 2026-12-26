//! Headless production switches. No request here reads a real session.
#![cfg(all(windows, not(feature = "bench")))]
use fast_protocol::{Answer, Code};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn invoke(arg: &str, input: Option<Vec<u8>>) -> (i32, Vec<u8>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fastedit"))
        .arg(arg)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let writer = input.map(|data| {
        let mut pipe = child.stdin.take().unwrap();
        std::thread::spawn(move || pipe.write_all(&data))
    });
    let pipe = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        pipe.take(fast_protocol::MOST as u64 + 1).read_to_end(&mut output).unwrap();
        output
    });
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("request did not end within the protocol deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some(writer) = writer {
        writer.join().unwrap().unwrap();
    }
    let code = child.wait().unwrap().code().unwrap();
    (code, reader.join().unwrap())
}

fn reply(input: &[u8], id: &str) -> Answer {
    let (exit, output) = invoke("--request", Some(input.to_vec()));
    assert_eq!(exit, 0);
    Answer::read(&output, id).expect("the response must be complete and for this request")
}

#[test]
fn reports_only_implemented_actions_and_no_window_is_needed() {
    let (exit, output) = invoke("--capabilities", None);
    assert_eq!(exit, 0);
    let fields = serde_json::from_slice::<serde_json::Value>(&output).unwrap();
    assert_eq!(fields["program"], "FastEdit");
    assert_eq!(fields["version"], 1);
    assert_eq!(fields["program_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(fields["actions"], serde_json::json!(["open", "show", "status", "moved"]));
    let answer = reply(br#"{"version":1,"request_id":"q1","action":"status","files":[{"path":"C:\\synthetic\\a"},{"path":"\\\\offline\\share\\b"}]}"#, "q1");
    assert_eq!(answer.code, Code::TAKEN);
    assert_eq!(answer.result["states"], serde_json::json!(["closed", "closed"]));
}

#[test]
fn the_real_program_rejects_malformed_oversize_and_unavailable_requests() {
    let (exit, output) = invoke("--request", None);
    assert_eq!(exit, 2);
    assert!(output.is_empty());
    assert_eq!(reply(b"", "").code, Code::MALFORMED);
    assert_eq!(reply(&vec![b' '; fast_protocol::MOST + 1], "").code, Code::TOO_LARGE);
    assert_eq!(reply(br#"{"version":1,"request_id":"q1","action":"table"}"#, "q1").code, Code::ACTION);
    assert_eq!(reply(br#"{"version":2,"request_id":"q1","action":"open"}"#, "q1").code, Code::VERSION);
    for name in [r"C:\con.txt", r"\\.\pipe\local", r"\\server\pipe\name", r"C:\test:extra", r"C:\a\..\b"] {
        let data = serde_json::json!({"version":1,"request_id":"q1","action":"open","files":[{"path":name}]}).to_string();
        assert_eq!(reply(data.as_bytes(), "q1").code, Code::PATH);
    }
}
