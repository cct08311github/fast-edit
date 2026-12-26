//! Test the exact protocol revision that Cargo resolved. Read the
//! upstream data files directly, without maintaining a second copy.
use fast_protocol::{is_path_accepted, Answer, Code, Request};
use serde_json::Value;
use std::{path::PathBuf, process::Command, sync::OnceLock};

fn samples(kind: &str, expected: usize) -> Vec<Value> {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    let root = FOLDER.get_or_init(|| {
        let out = Command::new(env!("CARGO"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["metadata", "--format-version=1", "--locked", "--offline", "--filter-platform", "x86_64-pc-windows-msvc"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let meta: Value = serde_json::from_slice(&out.stdout).unwrap();
        let mut packages = meta["packages"].as_array().unwrap().iter().filter(|p| p["name"] == "fast-protocol");
        let path = PathBuf::from(packages.next().unwrap()["manifest_path"].as_str().unwrap());
        assert!(packages.next().is_none());
        assert!(path.ends_with("protocol/rust/Cargo.toml"));
        path.parent().unwrap().parent().unwrap().join("cases")
    });
    let bytes = std::fs::read(root.join(format!("{kind}.json"))).unwrap();
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    let Value::Array(cases) = doc["cases"].take() else { panic!("missing sample set: {kind}") };
    assert_eq!(cases.len(), expected, "{kind}");
    cases
}

fn data(case: &Value) -> Vec<u8> {
    if let Some(s) = case["text"].as_str() {
        return s.as_bytes().to_vec();
    }
    if let Some(hex) = case["hex"].as_str() {
        assert!(hex.len().is_multiple_of(2) && hex.is_ascii());
        return (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
    }
    let repeat = &case["repeat"];
    let part = repeat["part"].as_str().unwrap();
    let n = usize::try_from(repeat["count"].as_u64().unwrap()).unwrap();
    assert!(part.len().checked_mul(n).unwrap() <= fast_protocol::MOST_WITH_CAPTURE);
    let mut text = repeat["before"].as_str().unwrap().to_string();
    text.push_str(&part.repeat(n));
    text.push_str(repeat["after"].as_str().unwrap());
    text.into_bytes()
}

#[test]
fn all_request_samples_match_the_shared_reader_and_round_trip() {
    for case in samples("requests", 149) {
        let result = match Request::read(&data(&case), |_| true) {
            Ok(request) => {
                assert_eq!(Request::read(&request.to_text().unwrap(), |_| true), Ok(request));
                Code::TAKEN
            }
            Err(e) => e.code,
        };
        assert_eq!(case["code"], result.0, "{}", case["name"]);
    }
}

#[test]
fn all_answer_samples_match_the_shared_reader_and_round_trip() {
    for case in samples("answers", 18) {
        let answer = Answer::read(&data(&case), "q1");
        assert_eq!(case["valid"], answer.is_some(), "{}", case["name"]);
        if let Some(answer) = answer {
            assert_eq!(Answer::read(&answer.to_text("q1"), "q1"), Some(answer));
        }
    }
}

#[test]
fn all_path_samples_match_the_shared_path_rules() {
    for case in samples("paths", 103) {
        let path = case["path"].as_str().map(String::from).or_else(|| {
            let units: Vec<_> =
                case["units"].as_array().unwrap().iter().map(|n| u16::try_from(n.as_u64().unwrap()).unwrap()).collect();
            String::from_utf16(&units).ok()
        });
        assert_eq!(case["accepted"], path.as_deref().is_some_and(is_path_accepted), "{case}");
    }
}
