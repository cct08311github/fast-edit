//! Answer status from the files the editor already knows about. No file system lookups.
use fast_protocol::{Answer, FileRef};
use fastedit_core::filelist::path_key;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::ops::Bound::{Included, Unbounded};

pub(super) type Identity = (u64, [u8; 16]);

/// A Windows name with an unpaired UTF-16 unit has no protocol spelling.
/// Keep complete parent components for folder queries, without inventing a
/// replacement character that could identify a different file.
#[cfg(windows)]
pub(super) fn known_name(path: &std::path::Path) -> Option<&str> {
    let raw = path.as_os_str().as_encoded_bytes();
    match std::str::from_utf8(raw) {
        Ok(name) => Some(name),
        Err(e) => {
            let prefix = std::str::from_utf8(&raw[..e.valid_up_to()]).ok()?;
            Some(&prefix[..=prefix.rfind(['\\', '/'])?])
        }
    }
}

/// The volume is a number. Each pair of file ID digits names one byte, in handle order.
pub(super) fn identity(file: &FileRef) -> Option<Identity> {
    let (volume, id) = file.identity()?;
    if volume.len() != 16
        || id.len() != 32
        || !volume
            .bytes()
            .chain(id.bytes())
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((u64::from_str_radix(volume, 16).ok()?, u128::from_str_radix(id, 16).ok()?.to_be_bytes()))
}

#[derive(Default)]
pub(super) struct Inventory {
    dirty: BTreeSet<String>,
    clean: BTreeSet<String>,
    // If several tabs match the same ID, a dirty one takes precedence.
    ids: HashMap<Identity, bool>,
    unidentified: bool,
}

// A trailing separator makes a prefix match mean "this file or below this folder".
// Keep just the full names, even for paths with thousands of components.
fn key(path: &str) -> String {
    let mut name = path_key(path);
    if !name.ends_with('\\') {
        name.push('\\');
    }
    name
}

// All names with this prefix sort together, so only the first candidate matters.
fn contains(paths: &BTreeSet<String>, name: &str) -> bool {
    paths.range::<str, _>((Included(name), Unbounded)).next().is_some_and(|p| p.starts_with(name))
}

impl Inventory {
    pub(super) fn uncertain(&mut self) {
        self.unidentified = true;
    }

    /// A file with an unrepresentable name still counts, even without an identity.
    pub(super) fn add(&mut self, path: Option<&str>, identity: Option<Identity>, dirty: bool) {
        if let Some(path) = path {
            let paths = if dirty { &mut self.dirty } else { &mut self.clean };
            paths.insert(key(path));
        }
        match identity {
            Some((volume, id)) if volume != 0 && volume != u64::MAX && id != [0; 16] && id != [0xff; 16] => {
                *self.ids.entry((volume, id)).or_default() |= dirty;
            }
            _ => self.uncertain(),
        }
    }

    fn state(&self, file: &FileRef) -> &'static str {
        let name = key(&file.path);
        let id = identity(file);
        let by_id = id.and_then(|i| self.ids.get(&i).copied());
        if by_id == Some(true) || contains(&self.dirty, &name) {
            "dirty"
        } else if by_id.is_some() || contains(&self.clean, &name) {
            "open"
        } else if self.unidentified || (id.is_none() && !self.ids.is_empty()) {
            // A different path alone cannot rule out another name for an open file.
            "unknown"
        } else {
            "closed"
        }
    }

    /// Neither the main window nor a cold request can see independent
    /// windows. Keep positive matches, but never infer absence from a miss.
    pub(super) fn answer_partial(mut self, files: &[FileRef]) -> Answer {
        self.uncertain();
        self.response(files)
    }

    #[cfg(test)]
    pub(super) fn answer(&self, files: &[FileRef]) -> Answer {
        self.response(files)
    }

    fn response(&self, files: &[FileRef]) -> Answer {
        let states = files.iter().map(|file| Value::from(self.state(file))).collect();
        Answer::with(Map::from_iter([("states".into(), Value::Array(states))]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fast_protocol::Code;
    use serde_json::json;

    const ID: Identity = (0x123456789abcdef0, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 255]);

    fn alias(path: &str) -> FileRef {
        FileRef { path: path.into(), volume: Some("123456789abcdef0".into()), file_id: Some("000102030405060708090a0b0c0d0eff".into()) }
    }

    #[test]
    fn compares_all_bytes_and_only_known_ids() {
        let mut file = alias(r"Z:\alias");
        assert_eq!(identity(&file), Some(ID));
        let mut inventory = Inventory::default();
        inventory.add(None, Some(ID), true);
        assert_eq!(inventory.state(&file), "dirty");
        file.volume = Some("223456789abcdef0".into());
        assert_eq!(inventory.state(&file), "closed");
        file.volume = Some("123456789abcdef0".into());
        file.file_id = Some("000102030405060708090a0b0c0d0efe".into());
        assert_eq!(inventory.state(&file), "closed");
        for digit in ["0", "f"] {
            let mut file = alias(r"Z:\alias");
            file.volume = Some(digit.repeat(16));
            assert_eq!(inventory.state(&file), "unknown");
            let mut file = alias(r"Z:\alias");
            file.file_id = Some(digit.repeat(32));
            assert_eq!(inventory.state(&file), "unknown");
        }
    }

    #[test]
    fn a_negative_answer_requires_every_open_file_to_be_identifiable() {
        let other = alias(r"D:\other");
        let no_id = FileRef::new(&other.path);
        let mut inventory = Inventory::default();
        assert_eq!(inventory.state(&no_id), "closed");
        inventory.add(Some(r"C:\file"), Some((1, [1; 16])), false);
        assert_eq!(inventory.state(&other), "closed");
        assert_eq!(inventory.state(&no_id), "unknown");
        inventory.add(None, None, true);
        assert_eq!(inventory.state(&other), "unknown");
        assert_eq!(inventory.state(&FileRef::new(r"C:\FILE")), "open");
        for id in [(0, ID.1), (u64::MAX, ID.1), (ID.0, [0; 16]), (ID.0, [255; 16])] {
            let mut inventory = Inventory::default();
            inventory.add(None, Some(id), true);
            assert_eq!(inventory.state(&other), "unknown");
        }
    }

    #[test]
    fn a_partial_inventory_never_proves_a_file_closed() {
        let mut known = Inventory::default();
        let mut other = alias(r"D:\other");
        other.volume = Some("223456789abcdef0".into());
        let files = [
            other,
            alias(r"Z:\alias"),
            FileRef::new(r"C:\folder"),
            FileRef::new(r"C:\folder\clean"),
        ];
        assert_eq!(
            Inventory::default().answer_partial(&files).result["states"],
            json!(["unknown", "unknown", "unknown", "unknown"])
        );
        known.add(Some(r"C:\folder\clean"), Some((7, [1; 16])), false);
        known.add(Some(r"C:\folder\edited"), Some(ID), true);
        assert_eq!(
            known.answer(&files).result["states"],
            json!(["closed", "dirty", "dirty", "open"])
        );
        assert_eq!(
            known.answer_partial(&files).result["states"],
            json!(["unknown", "dirty", "dirty", "open"])
        );
    }

    #[test]
    fn a_folder_id_cannot_exclude_a_descendant_open_under_an_alias() {
        let mut known = Inventory::default();
        known.add(Some(r"C:\work\file"), Some((7, [1; 16])), true);
        let folders = [alias(r"S:\work"), alias(r"C:\work")];
        assert_eq!(known.answer_partial(&folders).result["states"], json!(["unknown", "dirty"]));
    }

    #[test]
    fn paths_and_aliases_compete_in_request_order_including_duplicates() {
        let mut inventory = Inventory::default();
        inventory.add(Some(r"C:\log"), Some(ID), false);
        inventory.add(Some(r"C:\note"), Some((1, [1; 16])), true);
        let files = [alias(r"Z:\alias"), alias(r"C:\NOTE"), FileRef::new(r"C:\missing"), alias(r"Z:\alias")];
        let answer = inventory.answer(&files);
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(answer.result["states"], json!(["open", "dirty", "unknown", "open"]));
        inventory.add(Some(r"D:\copy"), Some(ID), true);
        inventory.add(Some(r"C:\log"), Some(ID), false);
        assert_eq!(inventory.state(&alias(r"C:\log")), "dirty");
    }

    #[test]
    fn folders_include_only_whole_components_and_use_the_strongest_match() {
        let mut inventory = Inventory::default();
        inventory.add(Some(r"\\?\C:\Area\A\one"), None, false);
        inventory.add(Some(r"C:\area\ab\sub\two"), None, true);
        inventory.add(Some(r"\\?\UNC\Server\Share\Été\three"), None, false);
        let files =
            [r"c:\", r"C:\AREA", r"C:\Area\a", r"C:\are", r"\\server\share", r"\\server\share\été", r"\\server\shar"].map(FileRef::new);
        assert_eq!(inventory.answer(&files).result["states"], json!(["dirty", "dirty", "open", "unknown", "open", "open", "unknown"]));
    }

    #[test]
    fn deep_paths_and_large_batches_do_not_need_a_scan_per_query() {
        let mut inventory = Inventory::default();
        let deep = format!(r"C:\{}file", r"a\".repeat(15_990));
        inventory.add(Some(&deep), None, true);
        assert_eq!(inventory.dirty.len(), 1);
        assert_eq!(inventory.state(&FileRef::new(r"C:\a\a")), "dirty");
        let mut files = Vec::new();
        for i in 0..10_000 {
            inventory.add(Some(&format!(r"D:\{i}\file")), None, i % 2 == 0);
            files.push(FileRef::new(format!(r"D:\{i}")));
        }
        let answer = inventory.answer(&files);
        let states = answer.result["states"].as_array().unwrap();
        assert_eq!(states.len(), files.len());
        for (i, state) in states.iter().enumerate() {
            assert_eq!(state, if i % 2 == 0 { "dirty" } else { "open" });
        }
    }

    #[test]
    fn invalid_identity_never_identifies_or_excludes_an_alias() {
        let mut inv = Inventory::default();
        inv.add(Some(r"C:\open\file.txt"), Some((1, [1; 16])), true);
        for (volume, file_id) in [
            (Some("+000000000000001".into()), Some("01".repeat(16))),
            (
                Some("0000000000000001".into()),
                Some(format!("+1{}", "01".repeat(15))),
            ),
            (Some("000000000000000A".into()), Some("01".repeat(16))),
            (Some("0000000000000001".into()), Some("0F".repeat(16))),
            (None, Some("01".repeat(16))),
            (Some("0000000000000001".into()), None),
        ] {
            let mut file = FileRef {
                path: r"D:\alias".into(),
                volume,
                file_id,
            };
            assert_eq!(identity(&file), None);
            assert_eq!(inv.state(&file), "unknown");
            file.path = r"C:\open".into();
            assert_eq!(inv.state(&file), "dirty");
        }
    }

    #[cfg(windows)]
    #[test]
    fn odd_utf16_in_a_leaf_keeps_the_drive_root_or_share_not_a_replacement_name() {
        use std::os::windows::ffi::OsStringExt;
        use std::path::Path;
        for (parent, query) in [(r"C:\", r"C:\"), (r"\\server\share\", r"\\server\share")] {
            let name = std::ffi::OsString::from_wide(&[97, 0xd800, 98]);
            let path = Path::new(parent).join(name);
            let prefix = known_name(&path);
            assert_eq!(prefix, Some(parent));
            let mut inv = Inventory::default();
            inv.add(prefix, None, false);
            let files = [FileRef::new(query), FileRef::new(format!("{parent}a�b"))];
            assert_eq!(
                inv.answer_partial(&files).result["states"],
                json!(["open", "unknown"])
            );
        }
    }
}
