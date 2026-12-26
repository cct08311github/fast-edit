//! Prepare replacements against one immutable document. Byte offsets
//! refer to the input, even when earlier replacements change its length.
use crate::document::HISTORY_BYTES;
use crate::tree::EditCost;
use crate::{Document, Snapshot};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    pub start: u64,
    pub end: u64,
    pub text: &'a str,
}

pub struct Batch {
    before: Snapshot,
    after: Snapshot,
    cost: EditCost,
    changed: bool,
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

/// Walk ordered boundaries from a known character start. In particular,
/// no amount of fixed lookbehind disambiguates every possible Big5 trail.
#[derive(Default)]
struct Boundaries {
    base: u64,
    data: Vec<u8>,
    next: usize,
}

impl Boundaries {
    fn require(&mut self, s: &Snapshot, offset: u64, cancel: &AtomicBool) -> io::Result<()> {
        const STEP: u64 = 64 * 1024;
        let enc = s.enc;
        if !offset.is_multiple_of(enc.unit() as u64) {
            return Err(invalid("範圍切斷編碼單位"));
        }
        loop {
            check_cancel(cancel)?;
            if self.data.is_empty() || self.next >= STEP as usize {
                self.base += self.next as u64;
                self.next = 0;
                // Keep the complete character and the next code unit in view.
                let end = s.len().min(self.base + STEP + 8);
                s.read_into(self.base, end, &mut self.data)?;
                if self.base == 0 {
                    let signature = s.signature().ok_or_else(|| invalid("尚未完成索引"))?;
                    if offset < signature {
                        return Err(invalid("範圍不可包含位元組順序標記"));
                    }
                }
            }
            let to = (offset - self.base).min(STEP) as usize;
            if enc.mbcs() {
                self.next = enc.step_to(&self.data, self.next, to);
            } else {
                self.next = enc.snap(&self.data, to);
                if self.next != to && self.base + to as u64 == offset {
                    return Err(invalid("範圍切斷字元"));
                }
                if self.next < to {
                    self.next += enc.char_len(&self.data[self.next..]).0;
                }
            }
            let at = self.base + self.next as u64;
            if at > offset {
                return Err(invalid("範圍切斷字元"));
            }
            if at == offset {
                if enc.splits_crlf(&self.data, self.next) {
                    return Err(invalid("範圍切斷換行"));
                }
                return Ok(());
            }
        }
    }
}

impl Snapshot {
    /// Background operation. All changes must be in ascending order, with
    /// no overlaps. Insertions at one position keep their original order.
    pub fn prepare(&self, changes: &[Change<'_>], cancel: &AtomicBool) -> io::Result<Batch> {
        let mut boundaries = Boundaries::default();
        let mut last = 0;
        for change in changes {
            if change.start < last || change.start > change.end || change.end > self.len() {
                return Err(invalid("修改範圍重疊、順序錯誤或超出文件"));
            }
            boundaries.require(self, change.start, cancel)?;
            boundaries.require(self, change.end, cancel)?;
            last = change.end;
        }
        let mut after = self.clone();
        let mut cost = EditCost::default();
        let mut edges = Vec::new();
        let mut original = Vec::new();
        for change in changes.iter().rev() {
            check_cancel(cancel)?;
            if self.cr_only() && change.text.contains('\n') {
                return Err(invalid("純 CR 文件請先統一換行格式"));
            }
            if change.text.len() as u64 > HISTORY_BYTES {
                return Err(invalid("取代文字超過復原容量"));
            }
            let bytes = self.enc.encode(change.text).map_err(|_| invalid("取代文字無法以目前編碼表示"))?;
            if self.enc.mbcs()
                && self.enc.rs().decode_without_bom_handling_and_without_replacement(&bytes).as_deref() != Some(change.text)
            {
                return Err(invalid("取代文字無法以目前編碼無損表示"));
            }
            if change.end - change.start == bytes.len() as u64 {
                self.read_into(change.start, change.end, &mut original)?;
                if original == bytes {
                    continue;
                }
            }
            if (after.len() - (change.end - change.start)).saturating_add(bytes.len() as u64) > i64::MAX as u64 {
                return Err(invalid("文件過大"));
            }
            let (next, delta) = after.replace(change.start, change.end, &bytes);
            cost.accumulate(delta);
            if cost.bytes() > HISTORY_BYTES {
                return Err(invalid("整批修改超過可復原的容量"));
            }
            // Record distances from the right, unaffected by earlier edits.
            let right = after.len() - change.end;
            edges.push((right + bytes.len() as u64, right));
            after = next;
        }
        let changed = !edges.is_empty();
        // A new neighbour must not turn malformed bytes outside a range
        // into part of the replacement, or a standalone CR into half a CRLF.
        let mut boundaries = Boundaries::default();
        for (start, end) in edges.into_iter().rev() {
            boundaries.require(&after, after.len() - start, cancel)?;
            boundaries.require(&after, after.len() - end, cancel)?;
        }
        check_cancel(cancel)?;
        Ok(Batch { before: self.clone(), after, cost, changed })
    }
}

impl Document {
    /// A stale result must not destroy redo or advance the revision.
    pub fn apply(&mut self, batch: Batch, caret: u64) -> io::Result<bool> {
        if self.snapshot().enc != batch.before.enc || !self.snapshot().same_as(&batch.before) {
            return Err(io::Error::other("文件已變更，未套用整批修改"));
        }
        if batch.changed {
            self.single(batch.after, batch.cost, caret)?;
        }
        Ok(batch.changed)
    }

    /// Synchronous convenience for small, already resident documents.
    pub fn edit_many(&mut self, changes: &[Change<'_>], caret: u64) -> io::Result<bool> {
        let batch = self.snapshot().prepare(changes, &AtomicBool::new(false))?;
        self.apply(batch, caret)
    }
}
