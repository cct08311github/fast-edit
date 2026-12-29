//! Background copies and conversions. Only a complete, indexed source escapes.
use super::{copy_name, create_private, index_threads, local_app_data};
use fastedit_core::convert::{convert, Report, Target};
use fastedit_core::{Enc, Snapshot, Source, SMALL_FILE};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_DELETE, FILE_SHARE_READ};

const SYNC: usize = 64 << 20;

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn wrong_size() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "本機副本長度與預期不符，已停止處理")
}

enum Storage {
    Memory(Vec<u8>),
    Disk { file: File, path: PathBuf, pending: usize },
}

struct Output {
    storage: Storage,
    len: u64,
    // set_len reserves space, so metadata alone cannot detect a short write.
    written: u64,
}

impl Output {
    fn memory(len: u64) -> io::Result<Self> {
        if len > SMALL_FILE {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len as usize).map_err(|e| io::Error::new(io::ErrorKind::OutOfMemory, e))?;
        Ok(Self { storage: Storage::Memory(bytes), len, written: 0 })
    }

    fn disk(base: &Path, len: u64, encrypted: bool) -> io::Result<Self> {
        let mut o = OpenOptions::new();
        o.read(true)
            .write(true)
            .create_new(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0);
        let (file, path) = create_private(base, "copies", &copy_name(), &mut o, encrypted)?;
        file.set_len(len)?;
        Ok(Self { storage: Storage::Disk { file, path, pending: 0 }, len, written: 0 })
    }

    fn finish(mut self, enc: Enc, cancel: &AtomicBool, on_page: Arc<dyn Fn() + Send + Sync>) -> io::Result<Arc<Source>> {
        check(cancel)?;
        if self.written != self.len {
            return Err(wrong_size());
        }
        self.flush()?;
        check(cancel)?;
        let source = match self.storage {
            Storage::Memory(bytes) => Source::from_bytes(bytes, enc),
            Storage::Disk { file, path, .. } => {
                if file.metadata()?.len() != self.len {
                    return Err(wrong_size());
                }
                let copy = Source::from_pinned(&path, file, self.len, on_page);
                // Count the copy itself. An original may change while it is read.
                if !copy.build_index(enc, index_threads(), cancel, &|_| {}) {
                    check(cancel)?;
                    return Err(io::Error::other("無法讀取本機副本以建立索引"));
                }
                copy
            }
        };
        check(cancel)?;
        Ok(source)
    }
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.len - self.written {
            return Err(wrong_size());
        }
        // Keep dirty data bounded even when a variable-size conversion block
        // straddles the boundary. Sync before accepting any more bytes so an
        // interrupted sync can never cause the caller to repeat a write.
        if matches!(self.storage, Storage::Disk { pending: SYNC, .. }) {
            self.flush()?;
        }
        let n = match &mut self.storage {
            Storage::Memory(buf) => buf.write(bytes)?,
            Storage::Disk { file, pending, .. } => {
                let n = file.write(&bytes[..bytes.len().min(SYNC - *pending)])?;
                *pending += n;
                n
            }
        };
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Storage::Disk { file, pending, .. } = &mut self.storage {
            if *pending != 0 {
                #[cfg(feature = "bench")]
                let _sync = crate::process_usage::DiskSync::begin();
                #[cfg(test)]
                super::interruption::at(super::interruption::Point::Sync)?;
                file.sync_data()?;
                *pending = 0;
            }
        }
        Ok(())
    }
}

/// A private local copy, deleted by Windows when the last handle closes.
pub fn local_copy(
    src: &Source,
    enc: Enc,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    on_page: Arc<dyn Fn() + Send + Sync>,
    encrypted: bool,
) -> io::Result<Arc<Source>> {
    check(cancel)?;
    let out = Output::disk(&local_app_data()?, src.len(), encrypted)?;
    copy_into(src, enc, cancel, progress, on_page, out)
}

fn copy_into(
    src: &Source,
    enc: Enc,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    on_page: Arc<dyn Fn() + Send + Sync>,
    mut out: Output,
) -> io::Result<Arc<Source>> {
    src.scan_blocks(cancel, |part| {
        out.write_all(part)?;
        progress(out.written);
        Ok(())
    })?;
    out.finish(enc, cancel, on_page)
}

/// Second pass after the caller has checked the report and confirmed warnings.
pub fn converted(
    s: &Snapshot,
    target: Target,
    positions: [u64; 3],
    expected: &Report,
    cancel: &AtomicBool,
    on_page: Arc<dyn Fn() + Send + Sync>,
    encrypted: bool,
) -> io::Result<Arc<Source>> {
    check(cancel)?;
    if expected.errors != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "檢查時發現無法轉換的內容，已停止轉換"));
    }
    let out = if s.len().max(expected.bytes) > SMALL_FILE {
        Output::disk(&local_app_data()?, expected.bytes, encrypted)?
    } else {
        Output::memory(expected.bytes)?
    };
    convert_into(s, target, positions, expected, cancel, on_page, out)
}

fn convert_into(
    s: &Snapshot,
    target: Target,
    positions: [u64; 3],
    expected: &Report,
    cancel: &AtomicBool,
    on_page: Arc<dyn Fn() + Send + Sync>,
    mut out: Output,
) -> io::Result<Arc<Source>> {
    let actual = convert(s, target, positions, &mut out, cancel)?;
    if actual.errors != 0 || &actual != expected {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "轉換結果與檢查時不符，已停止轉換"));
    }
    let enc = match target {
        Target::Encoding { enc, .. } => enc,
        Target::Newlines(_) => s.enc,
    };
    out.finish(enc, cancel, on_page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{is_encrypted, tests::IGNORE_ENCRYPTION, unique};
    use fastedit_core::convert::Eol;
    use std::fs;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ENCRYPTED;

    const TARGET: Target = Target::Encoding { enc: Enc::Utf16Be, bom: true };
    const POS: [u64; 3] = [0, 1, 5];

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            let project = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
            let work = project.join(".work");
            fs::create_dir_all(&work).unwrap();
            let base = work.join(format!("transform-{}", unique()));
            fs::create_dir(&base).unwrap();
            Self(base)
        }

        fn with_copy_base<T>(&self, run: impl FnOnce() -> T) -> T {
            crate::files::with_test_data(&self.0, run)
        }

        fn copies(&self) -> Vec<PathBuf> {
            fs::read_dir(self.0.join("FastEdit").join("copies")).unwrap().map(|e| e.unwrap().path()).collect()
        }

        fn convert(&self, s: &Snapshot, report: &Report, encrypted: bool) -> io::Result<Arc<Source>> {
            let out = Output::disk(&self.0, report.bytes, encrypted)?;
            convert_into(s, TARGET, POS, report, &AtomicBool::new(false), Arc::new(|| {}), out)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            // Remove only empty test directories. A leaked file must remain visible.
            let dir = self.0.join("FastEdit");
            let _ = fs::remove_dir(dir.join("copies"));
            let _ = fs::remove_dir(dir);
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn snapshot(bytes: &[u8]) -> Snapshot {
        Snapshot::from_source(Source::from_bytes(bytes.to_vec(), Enc::Utf8), Enc::Utf8)
    }

    fn inspect(s: &Snapshot, target: Target) -> Report {
        convert(s, target, POS, &mut io::sink(), &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn local_copy_keeps_empty_and_nonempty_files_until_the_last_handle_closes() {
        let b = Sandbox::new();
        b.with_copy_base(|| {
            let cancelled = AtomicBool::new(true);
            let empty = Source::from_bytes(Vec::new(), Enc::Utf8);
            let stopped = local_copy(&empty, Enc::Utf8, &cancelled, &|_| panic!(), Arc::new(|| {}), false);
            assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
            assert!(!b.0.join("FastEdit").exists());
            for bytes in [b"".as_slice(), b"first\nsecond"] {
                let source = Source::from_bytes(bytes.to_vec(), Enc::Utf8);
                let done = std::cell::Cell::new(0);
                let progress = |n| done.set(n);
                let copy = local_copy(&source, Enc::Utf8, &AtomicBool::new(false), &progress, Arc::new(|| {}), false).unwrap();
                assert!(!copy.in_memory());
                assert_eq!(copy.len(), source.len());
                assert_eq!(done.get(), source.len());
                assert_eq!(copy.index().unwrap().total, if bytes.is_empty() { 0 } else { 1 });
                let mut got = vec![0; bytes.len()];
                copy.read_at(0, &mut got).unwrap();
                assert_eq!(got, bytes);
                let held = copy.clone();
                drop(copy);
                assert_eq!(b.copies().len(), 1);
                drop(held);
                assert!(b.copies().is_empty());
            }
        });
    }

    #[test]
    fn cancellation_precedes_conversion_and_creation_of_a_large_output() {
        let b = Sandbox::new();
        let s = snapshot(b"input");
        let mut report = inspect(&s, TARGET);
        for size in [report.bytes, SMALL_FILE + 1] {
            report.bytes = size;
            let stopped = b.with_copy_base(|| {
                converted(&s, TARGET, POS, &report, &AtomicBool::new(true), Arc::new(|| panic!()), true)
            });
            assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
            assert!(!b.0.join("FastEdit").try_exists().unwrap());
        }
    }

    #[test]
    fn converted_uses_disk_if_either_length_exceeds_the_limit() {
        use fastedit_core::{Document, EditKind};
        use std::io::{Seek, SeekFrom};
        let b = Sandbox::new();
        let cancel = AtomicBool::new(false);
        // Reuse a single file-backed input. Only the result at the limit needs a large buffer.
        let path = b.0.join("input");
        let mut file = OpenOptions::new().read(true).write(true).create_new(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0).open(&path).unwrap();
        file.write_all(b"a\nb").unwrap();
        file.seek(SeekFrom::Start(SMALL_FILE - 1)).unwrap();
        file.write_all(b"z").unwrap();
        let input = Source::from_pinned(&path, file, SMALL_FILE, Arc::new(|| {}));
        assert!(input.build_index(Enc::Utf8, 1, &cancel, &|_| {}));
        let mut doc = Document::new(Snapshot::from_source(input, Enc::Utf8));
        let check = |s: &Snapshot, eol, prefix: &[u8], len, disk: bool| {
            let target = Target::Newlines(eol);
            let report = inspect(s, target);
            assert!(report.changed && report.errors == 0);
            assert_eq!(report.bytes, len);
            let copy = b.with_copy_base(|| converted(s, target, POS, &report, &cancel, Arc::new(|| {}), false)).unwrap();
            assert_eq!(copy.in_memory(), !disk);
            assert_eq!(copy.len(), len);
            let mut got = vec![0; prefix.len()];
            copy.read_at(0, &mut got).unwrap();
            assert_eq!(got, prefix);
            let mut last = [0];
            copy.read_at(len - 1, &mut last).unwrap();
            assert_eq!(&last, b"z");
            let index = copy.index().unwrap();
            assert_eq!((index.total, index.cr_only, index.first_crlf), (1, eol == Eol::Cr, Some(eol == Eol::CrLf)));
            if disk {
                assert_eq!(b.copies().len(), 1);
                drop(copy);
                assert!(b.copies().is_empty());
            } else {
                assert!(!b.0.join("FastEdit").exists());
            }
        };
        assert_eq!(doc.snapshot().len(), SMALL_FILE);
        check(doc.snapshot(), Eol::Cr, b"a\rb", SMALL_FILE, false);
        check(doc.snapshot(), Eol::CrLf, b"a\r\nb", SMALL_FILE + 1, true);
        doc.try_edit(1, 1, b"\r", 1, EditKind::Single).unwrap();
        assert_eq!(doc.snapshot().len(), SMALL_FILE + 1);
        check(doc.snapshot(), Eol::Lf, b"a\nb", SMALL_FILE, true);
        drop(doc);
        assert!(!path.exists());
    }

    #[test]
    fn memory_and_disk_match_and_index_the_destination_encoding() {
        let b = Sandbox::new();
        let s = snapshot("a上\r\n乙\n".as_bytes());
        let r = inspect(&s, TARGET);
        let cancel = AtomicBool::new(false);
        let memory = converted(&s, TARGET, POS, &r, &cancel, Arc::new(|| {}), true).unwrap();
        let disk = b.convert(&s, &r, false).unwrap();
        assert!(memory.in_memory() && !disk.in_memory());
        assert_eq!(b.copies().len(), 1);
        let expected = Enc::Utf16Be.encode("\u{feff}a上\r\n乙\n").unwrap();
        for copy in [&memory, &disk] {
            assert_eq!(copy.len(), expected.len() as u64);
            let mut bytes = vec![0; expected.len()];
            copy.read_at(0, &mut bytes).unwrap();
            assert_eq!(bytes, expected);
            let index = copy.index().unwrap();
            assert_eq!(index.total, 2);
            assert!(index.mixed && index.first_crlf == Some(true));
        }
        let second = Snapshot::from_source(disk, Enc::Utf16Be);
        let to = Target::Newlines(Eol::Cr);
        let cr = converted(&second, to, POS, &inspect(&second, to), &cancel, Arc::new(|| {}), false).unwrap();
        assert!(cr.index().unwrap().cr_only);
        assert_eq!(cr.index().unwrap().total, 2);
        drop(second);
        assert!(b.copies().is_empty());
    }

    #[test]
    fn encryption_is_verified_before_writing_or_conversion_fails_closed() {
        let b = Sandbox::new();
        let s = snapshot(b"private");
        let r = inspect(&s, TARGET);
        let probe = b.0.join("probe");
        let available = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .attributes(FILE_ATTRIBUTE_ENCRYPTED.0)
            .open(&probe)
            .is_ok_and(|file| is_encrypted(&file.metadata().unwrap()));
        for ignored in [false, true] {
            let _ignore = crate::files::tests::scoped(&IGNORE_ENCRYPTION, ignored);
            for direct_copy in [false, true] {
                let result = if direct_copy {
                    let src = Source::from_bytes(b"private".to_vec(), Enc::Utf8);
                    b.with_copy_base(|| local_copy(&src, Enc::Utf8, &AtomicBool::new(false), &|_| {}, Arc::new(|| {}), true))
                } else {
                    b.convert(&s, &r, true)
                };
                match result {
                    Err(e) if ignored => assert!(e.to_string().contains("無法建立加密的檔案")),
                    Err(e) => assert!(!available, "{e}"),
                    Ok(copy) => {
                        // Even a file created without the flag can inherit encryption.
                        let paths = b.copies();
                        assert_eq!(paths.len(), 1);
                        assert!(is_encrypted(&fs::metadata(&paths[0]).unwrap()));
                        drop(copy);
                    }
                }
                assert!(b.copies().is_empty());
            }
        }
    }

    #[test]
    fn losing_input_after_one_block_discards_the_output_only() {
        let b = Sandbox::new();
        // The first 64 KiB block and its three lookahead bytes still exist.
        let bytes = vec![b'a'; 65540];
        let r = inspect(&snapshot(&bytes), TARGET);
        let mut disk = Output::disk(&b.0, bytes.len() as u64, false).unwrap();
        disk.write_all(&bytes).unwrap();
        disk.flush().unwrap();
        let Storage::Disk { file, path, .. } = disk.storage else { unreachable!() };
        let writer = file.try_clone().unwrap();
        let src = Source::from_pinned(&path, file, bytes.len() as u64, Arc::new(|| {}));
        assert!(src.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
        let s = Snapshot::from_source(src, Enc::Utf8);
        assert_eq!(s.signature(), Some(0));
        // The index and first pass must succeed before the simulated loss.
        assert_eq!(inspect(&s, TARGET), r);
        writer.set_len(bytes.len() as u64 - 1).unwrap();
        drop(writer);
        assert_eq!(s.base().unwrap().read_failures(), 0);
        assert!(b.convert(&s, &r, false).is_err());
        assert!(s.base().unwrap().read_failures() > 0);
        assert_eq!(b.copies(), [path]);
        drop(s);
        assert!(b.copies().is_empty());
    }

    #[test]
    fn a_failed_sync_accepts_no_more_bytes_and_keeps_the_pending_count() {
        use crate::files::interruption::{fail_at, Point};
        let b = Sandbox::new();
        let mut out = Output::disk(&b.0, 3, false).unwrap();
        out.write_all(b"a").unwrap();
        let Storage::Disk { pending, .. } = &mut out.storage else { unreachable!() };
        *pending = SYNC;
        let failure = fail_at(Point::Sync, 112, || out.write(b"bc")).unwrap_err();
        assert_eq!(failure.raw_os_error(), Some(112));
        assert_eq!(out.written, 1);
        assert!(matches!(out.storage, Storage::Disk { pending: SYNC, .. }));
        out.write_all(b"bc").unwrap();
        let src = out.finish(Enc::Utf8, &AtomicBool::new(false), Arc::new(|| {})).unwrap();
        let mut bytes = [0; 3];
        src.read_at(0, &mut bytes).unwrap();
        assert_eq!(&bytes, b"abc");
        drop(src);
        assert!(b.copies().is_empty());
    }

    #[test]
    fn a_cancelled_or_short_background_copy_never_becomes_a_source() {
        let b = Sandbox::new();
        let mut input = Output::disk(&b.0, 3, false).unwrap();
        input.write_all(b"abc").unwrap();
        input.flush().unwrap();
        let Storage::Disk { file, path, .. } = input.storage else { unreachable!() };
        let writer = file.try_clone().unwrap();
        let src = Source::from_pinned(&path, file, 3, Arc::new(|| {}));
        let cancel = AtomicBool::new(false);
        let copy = || {
            let out = Output::disk(&b.0, 3, false).unwrap();
            copy_into(&src, Enc::Utf8, &cancel, &|n| {
                assert_eq!(n, 3);
                cancel.store(true, Ordering::Relaxed);
            }, Arc::new(|| {}), out).err().unwrap()
        };
        assert_eq!(copy().kind(), io::ErrorKind::Interrupted);
        assert!(cancel.swap(false, Ordering::Relaxed));
        assert_eq!(b.copies().as_slice(), std::slice::from_ref(&path));
        writer.set_len(2).unwrap();
        assert_eq!(copy().kind(), io::ErrorKind::UnexpectedEof);
        assert!(!cancel.load(Ordering::Relaxed));
        assert_eq!(b.copies(), [path]);
        drop((src, writer));
        assert!(b.copies().is_empty());
    }

    #[test]
    fn a_block_crossing_the_sync_boundary_is_split_without_repeating_bytes() {
        let b = Sandbox::new();
        let mut out = Output::disk(&b.0, 3, false).unwrap();
        let Storage::Disk { pending, .. } = &mut out.storage else { unreachable!() };
        // Exercise the last byte of a batch without a 64 MiB fixture.
        *pending = SYNC - 1;
        assert_eq!(out.write(b"abc").unwrap(), 1);
        out.write_all(b"bc").unwrap();
        assert!(matches!(out.storage, Storage::Disk { pending: 2, .. }));
        let source = out.finish(Enc::Utf8, &AtomicBool::new(false), Arc::new(|| {})).unwrap();
        let mut bytes = [0; 3];
        source.read_at(0, &mut bytes).unwrap();
        assert_eq!(&bytes, b"abc");
        drop(source);
        assert!(b.copies().is_empty());
    }

    #[test]
    fn failed_checks_discard_every_partial_copy() {
        let b = Sandbox::new();
        let s = snapshot(b"abc");
        let r = inspect(&s, TARGET);
        let bad = snapshot(b"abc\xff");
        let errors = inspect(&bad, TARGET);
        assert_ne!(errors.errors, 0);
        let cancel = AtomicBool::new(false);
        assert!(converted(&bad, TARGET, POS, &errors, &cancel, Arc::new(|| {}), false).is_err());
        assert!(b.convert(&bad, &r, false).is_err());
        for changed in [
            Report { positions: [42; 3], ..r.clone() },
            Report { bytes: r.bytes - 1, ..r.clone() },
            Report { bytes: r.bytes + 1, ..r.clone() },
        ] {
            assert!(b.convert(&s, &changed, false).is_err());
            assert!(converted(&s, TARGET, POS, &changed, &cancel, Arc::new(|| {}), false).is_err());
        }
        assert!(Output::memory(SMALL_FILE + 1).is_err());
        assert!(b.copies().is_empty());
    }

    #[test]
    fn a_preallocated_file_never_conceals_truncation_or_cancellation() {
        let b = Sandbox::new();
        let finish = |out: Output, stop| out.finish(Enc::Utf8, &AtomicBool::new(stop), Arc::new(|| {}));
        let mut short = Output::disk(&b.0, 4, false).unwrap();
        short.write_all(b"abc").unwrap();
        assert!(finish(short, false).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData));
        let mut stopped = Output::disk(&b.0, 3, false).unwrap();
        stopped.write_all(b"abc").unwrap();
        assert!(finish(stopped, true).is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
        let mut truncated = Output::disk(&b.0, 3, false).unwrap();
        truncated.write_all(b"abc").unwrap();
        let Storage::Disk { file, .. } = &truncated.storage else { unreachable!() };
        file.set_len(1).unwrap();
        assert!(finish(truncated, false).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData));
        assert!(b.copies().is_empty());
    }
}
