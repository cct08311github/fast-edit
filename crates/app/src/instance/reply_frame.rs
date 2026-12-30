//! Test caller for --request. Production framing belongs to fast-protocol.
use std::io::{self, Read};

/// Only a clean EOF before the first byte can mean no reply (exit code 2).
/// A successful caller closes its pipe at the end of the frame, not at EOF.
pub fn read(mut pipe: impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = [0; 4];
    if let Err(error) = pipe.read_exact(&mut prefix[..1]) {
        return if error.kind() == io::ErrorKind::UnexpectedEof {
            Ok(None)
        } else {
            Err(error)
        };
    }
    pipe.read_exact(&mut prefix[1..])?;
    let n = u32::from_le_bytes(prefix) as usize;
    if !(1..=fast_protocol::MOST).contains(&n) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; n];
    pipe.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}

#[test]
fn a_reply_is_one_complete_length_delimited_object_without_waiting_for_eof() {
    let payload = r#"{"version":1,"request_id":"sample","code":0,"message":"文字"}"#.as_bytes();
    let bytes = [&(payload.len() as u32).to_le_bytes()[..], payload, b"later"].concat();
    let mut remaining = bytes.as_slice();
    let answer = read(&mut remaining).unwrap().unwrap();
    assert_eq!(answer, payload);
    assert_eq!(remaining, b"later");
    assert_eq!(
        fast_protocol::Answer::read(&answer, "sample").unwrap().code,
        fast_protocol::Code::TAKEN
    );

    assert!(read(&[][..]).unwrap().is_none());
    for end in 1..4 + payload.len() {
        assert_eq!(
            read(&bytes[..end]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
    for n in [0, fast_protocol::MOST as u32 + 1, u32::MAX] {
        assert_eq!(
            read(&n.to_le_bytes()[..]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    assert!(read(payload).is_err());
    let limit = fast_protocol::MOST;
    let mut full = (limit as u32).to_le_bytes().to_vec();
    full.resize(limit + 4, 0x20);
    assert_eq!(read(&full[..]).unwrap().unwrap().len(), limit);
}
