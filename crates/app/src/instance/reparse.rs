//! Read only the substitute name supplied by the handle used for the
//! attribute check. A second open by name may reach a different object.
const JUNCTION: u32 = 0xa000_0003;
const SYMLINK: u32 = 0xa000_000c;

#[cfg(windows)]
pub(crate) fn read(file: &std::fs::File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::MAXIMUM_REPARSE_DATA_BUFFER_SIZE;
    use windows::Win32::System::IO::DeviceIoControl;

    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00a8;
    let mut data = [0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut returned = 0;
    // SAFETY: this is a synchronous handle opened with OPEN_REPARSE_POINT.
    // It stays open and both output buffers stay writable throughout.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(data.as_mut_ptr().cast()),
            data.len() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    target(data.get(..returned as usize)?)
}

fn target(raw: &[u8]) -> Option<String> {
    // REPARSE_DATA_BUFFER offsets and lengths are bytes from PathBuffer.
    // The symlink variant has an extra DWORD of flags before that buffer.
    let tag = u32::from_le_bytes(raw.get(..4)?.try_into().ok()?);
    let size = u16::from_le_bytes(raw.get(4..6)?.try_into().ok()?) as usize;
    let body = raw.get(8..8 + size)?;
    let offset = u16::from_le_bytes(body.get(..2)?.try_into().ok()?) as usize;
    let bytes = u16::from_le_bytes(body.get(2..4)?.try_into().ok()?) as usize;
    if bytes == 0 || !offset.is_multiple_of(2) || !bytes.is_multiple_of(2) {
        return None;
    }
    let (names, relative) = match tag {
        JUNCTION => (body.get(8..)?, false),
        SYMLINK => {
            let flags = u32::from_le_bytes(body.get(8..12)?.try_into().ok()?);
            if flags > 1 {
                return None;
            }
            (body.get(12..)?, flags == 1)
        }
        _ => return None,
    };
    let units = names
        .get(offset..offset + bytes)?
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]));
    let name = char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()?;
    if name.contains(['\0', '/']) {
        return None;
    }
    // Do not reinterpret an unknown NT device as a folder on this drive.
    if relative {
        if name.starts_with('\\') || name.contains(':') || name.starts_with("Volume{") {
            return None;
        }
    } else if !name.starts_with(r"\??\") {
        return None;
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(tag: u32, flags: u32, target: &str) -> Vec<u8> {
        // The display name comes first. Only the substitute name is authoritative.
        let display = r"C:\display";
        let k = display.encode_utf16().count() as u16 * 2;
        let n = target.encode_utf16().count() as u16 * 2;
        let mut data = tag.to_le_bytes().to_vec();
        for field in [0u16, 0, k, n, 0, k] {
            data.extend(field.to_le_bytes());
        }
        if tag == SYMLINK {
            data.extend(flags.to_le_bytes());
        }
        for unit in display.encode_utf16().chain(target.encode_utf16()) {
            data.extend(unit.to_le_bytes());
        }
        let size = (data.len() - 8) as u16;
        data[4..6].copy_from_slice(&size.to_le_bytes());
        data
    }

    #[test]
    fn the_open_link_supplies_its_substitute_name_not_its_display_name() {
        for (tag, flags, name) in [
            (JUNCTION, 0, r"\??\C:\資料"),
            (SYMLINK, 0, r"\??\UNC\server\share\資料"),
            (SYMLINK, 1, r"..\資料\📄"),
        ] {
            let raw = data(tag, flags, name);
            assert_eq!(target(&raw).as_deref(), Some(name));
            for n in 0..raw.len() {
                assert_eq!(target(&raw[..n]), None, "{n}");
            }
        }
    }

    #[test]
    fn ambiguous_link_data_never_supplies_a_target() {
        for (tag, flags, name) in [
            (0, 0, r"\??\C:\a"),
            (JUNCTION, 0, "relative"),
            (SYMLINK, 2, r"\??\C:\a"),
            (SYMLINK, 1, r"\??\C:\a"),
            (SYMLINK, 1, r"C:\a"),
            (SYMLINK, 1, r"\top"),
            (SYMLINK, 1, r"Volume{a}\data"),
            (SYMLINK, 1, r"\Device\HarddiskVolume2\top"),
            (SYMLINK, 1, r"\DosDevices\UNC\server\share"),
            (SYMLINK, 1, r"\\server\share"),
            (SYMLINK, 0, r"\Device\Mup\server\share"),
            (SYMLINK, 0, r"\DosDevices\UNC\server\share"),
            (SYMLINK, 1, ""),
            (SYMLINK, 1, "a\0b"),
        ] {
            assert_eq!(target(&data(tag, flags, name)), None, "{name:?}");
        }
        let raw = data(SYMLINK, 1, "item");
        for (index, value) in [
            (8, 1u16),
            (10, 3),
            (8, u16::MAX - 1),
            (10, u16::MAX - 1),
            (raw.len() - 2, 0xd800),
        ] {
            let mut bad = raw.clone();
            bad[index..index + 2].copy_from_slice(&value.to_le_bytes());
            assert_eq!(target(&bad), None, "{index}: {value}");
        }
    }
}
