//! Save-time access checks are tied to handles, not mutable path names.
use super::wide;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::{ReOpenFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, WRITE_OWNER};
use windows::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(super) struct Descriptor(PSECURITY_DESCRIPTOR);

// All five can be queried with READ_CONTROL. Do not request the auditing
// ACL or enable a privilege to save a file.
const FILE_ACCESS: OBJECT_SECURITY_INFORMATION = OBJECT_SECURITY_INFORMATION(
    DACL_SECURITY_INFORMATION.0 | OWNER_SECURITY_INFORMATION.0 | LABEL_SECURITY_INFORMATION.0
        | ATTRIBUTE_SECURITY_INFORMATION.0 | SCOPE_SECURITY_INFORMATION.0,
);

fn require_supported_policy(kind: u32) -> io::Result<()> {
    use windows::Win32::System::SystemServices::{
        SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE, SYSTEM_SCOPED_POLICY_ID_ACE_TYPE,
    };
    if matches!(kind, SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE | SYSTEM_SCOPED_POLICY_ID_ACE_TYPE) {
        return Err(io::Error::other("無法保留資源屬性或中央存取原則，請另存新檔"));
    }
    Ok(())
}

// SYSTEM_MANDATORY_LABEL_ACE ends in a variable-length SID. An integrity
// level has exactly one RID (S-1-16-level), which fits the SDK's SID.
#[repr(C)]
#[derive(PartialEq)]
pub(super) struct MandatoryLabel {
    header: ACE_HEADER,
    policy: u32,
    sid: SID,
}

impl MandatoryLabel {
    fn valid(&self) -> bool {
        use windows::Win32::System::SystemServices::{SID_REVISION, SYSTEM_MANDATORY_LABEL_ACE_TYPE};
        u32::from(self.header.AceType) == SYSTEM_MANDATORY_LABEL_ACE_TYPE
            && usize::from(self.header.AceSize) == size_of::<Self>()
            && u32::from(self.sid.Revision) == SID_REVISION
            && self.sid.SubAuthorityCount == 1
            && self.sid.IdentifierAuthority == SECURITY_MANDATORY_LABEL_AUTHORITY
    }
}

/// Examine only the trustee field of top-level ACEs in the DACL emitted
/// by Windows. Conditional expressions can themselves contain parentheses,
/// quoted text and semicolons. Reject an incomplete descriptor.
fn owner_rights(sddl: &str) -> io::Result<bool> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let mut depth = 0usize;
    let mut quoted = false;
    for (at, byte) in sddl.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' => {
                if depth == 0 {
                    let fields = sddl[at + 1..].split(['(', ')']).next().ok_or_else(invalid)?;
                    let trustee = fields.split(';').nth(5).filter(|s| !s.is_empty()).ok_or_else(invalid)?;
                    if matches!(trustee, "OW" | "S-1-3-4") {
                        return Ok(true);
                    }
                }
                depth += 1;
            }
            b')' => depth = depth.checked_sub(1).ok_or_else(invalid)?,
            _ => {}
        }
    }
    if depth != 0 || quoted {
        return Err(invalid());
    }
    Ok(false)
}

/// Whose the new file is once it has the original's access list.
pub(super) enum Owned {
    /// The original owner's.
    Original,
    /// The current user's, which the person agreed to. Holds what was seen.
    Mine(Descriptor),
    /// The current user's, and nobody has been asked yet. Nothing was changed.
    Ask,
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: either constructor obtains its own LocalAlloc allocation.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

impl Descriptor {
    pub(super) fn of(file: &File) -> io::Result<Self> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: both the handle and the output pointer live through the call.
        let e = unsafe {
            GetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                FILE_ACCESS,
                None,
                None,
                None,
                None,
                Some(&mut sd),
            )
        };
        if e.is_err() {
            return Err(io::Error::from_raw_os_error(e.0 as i32));
        }
        let captured = Self(sd);
        captured.owner()?.ok_or(io::ErrorKind::InvalidData)?;
        captured.labels()?;
        Ok(captured)
    }

    /// Windows creates the empty EFS destination by name. Restrict that
    /// brief handoff to its owner and the system, ignoring folder inheritance.
    pub(super) fn private() -> io::Result<Self> {
        // DuplicateEncryptionInfoFile returns no handle. Bind its ACL to
        // this creation with an independent, one-use deny-only SID. It
        // creates no account and grants no rights. The original file's
        // access list replaces this template before any content is written.
        let tag = u128::from_be_bytes(super::new_id()?);
        let [a, b, c, d] = [0, 32, 64, 96].map(|n| (tag >> n) as u32);
        Self::parse(&format!("D:P(D;;FA;;;S-1-5-21-{a}-{b}-{c}-{d})(A;;FA;;;OW)(A;;FA;;;SY)"))
    }

    // Model private per-user application data under the test tree. Its
    // parent (such as an Actions workspace) can have a much wider ACL.
    #[cfg(test)]
    pub(super) fn test_directory() -> io::Result<Self> {
        Self::parse("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)")
    }

    fn parse(sddl: &str) -> io::Result<Self> {
        let name = wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: terminated UTF-16 input, live output pointer.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(name.as_ptr()), SDDL_REVISION_1, &mut sd, None) }?;
        Ok(Self(sd))
    }

    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0 .0,
            bInheritHandle: false.into(),
        }
    }

    /// Ignore only flags recording how inheritance was performed. Keep
    /// the protected bit, every ACE and the order in which Windows uses them.
    pub(super) fn text(&self) -> io::Result<String> {
        // Null and empty DACLs have opposite meanings. A string without
        // entries cannot establish which one we were given.
        self.dacl()?;
        let s = self.serialize(DACL_SECURITY_INFORMATION)?;
        let (flags, list) = s.split_at(s.find('(').unwrap_or(s.len()));
        if !flags.starts_with("D:") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let prefix = if list.is_empty() { "D:" } else { "" };
        let protection = if self.control()? & SE_DACL_PROTECTED.0 != 0 { "P" } else { "" };
        Ok(format!("{prefix}{protection}{list}"))
    }

    fn serialize(&self, what: OBJECT_SECURITY_INFORMATION) -> io::Result<String> {
        let mut t = PWSTR::null();
        // SAFETY: the descriptor is owned and the returned allocation is
        // freed once, even if decoding its string fails.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(self.0, SDDL_REVISION_1, what, &mut t, None)?;
            let decoded = t.to_string();
            let _ = LocalFree(Some(HLOCAL(t.0.cast())));
            decoded.map_err(|_| io::ErrorKind::InvalidData.into())
        }
    }

    /// SACL string conversion can omit mandatory labels. Compare the
    /// returned entries themselves and refuse unsupported policies.
    pub(super) fn labels(&self) -> io::Result<Vec<MandatoryLabel>> {
        use windows::Win32::System::SystemServices::SYSTEM_MANDATORY_LABEL_ACE_TYPE;
        let invalid = || io::Error::other("無法讀取檔案的完整性標籤");
        let (mut present, mut defaulted) = (false.into(), false.into());
        let mut acl = std::ptr::null_mut();
        // SAFETY: the descriptor owns the ACL and all its entries throughout.
        unsafe { GetSecurityDescriptorSacl(self.0, &mut present, &mut acl, &mut defaulted)? };
        let mut labels = Vec::new();
        if !present.as_bool() || acl.is_null() {
            return Ok(labels);
        }
        // SAFETY: check the ACL before asking for entries by index.
        if !unsafe { IsValidAcl(acl) }.as_bool() {
            return Err(invalid());
        }
        // SAFETY: a valid ACL contains the indicated number of ACEs.
        let count = unsafe { (*acl).AceCount };
        for index in 0..u32::from(count) {
            let mut entry = std::ptr::null_mut();
            // SAFETY: a successful GetAce on this valid ACL returns at
            // least an ACE_HEADER. Check its type and size before reading
            // the policy and the single-RID SID. No pointers escape.
            let label = unsafe {
                GetAce(acl, index, &mut entry)?;
                let header = entry.cast::<ACE_HEADER>().read_unaligned();
                require_supported_policy(u32::from(header.AceType))?;
                if u32::from(header.AceType) != SYSTEM_MANDATORY_LABEL_ACE_TYPE
                    || usize::from(header.AceSize) != size_of::<MandatoryLabel>()
                {
                    return Err(invalid());
                }
                entry.cast::<MandatoryLabel>().read_unaligned()
            };
            if !label.valid() {
                return Err(invalid());
            }
            labels.push(label);
        }
        Ok(labels)
    }

    fn same_labels(&self, other: &Self) -> io::Result<()> {
        // Creation templates describe the DACL only. An original file
        // always has an owner, even when it has no mandatory label.
        if self.owner()?.is_some() && self.labels()? != other.labels()? {
            return Err(io::Error::other("無法保留檔案的完整性標籤，請另存新檔"));
        }
        Ok(())
    }

    /// The question outlives the security descriptor on the saving thread.
    pub(super) fn owner_sid(&self) -> io::Result<super::OwnerSid> {
        let sid = self.owner()?.ok_or(io::ErrorKind::InvalidData)?;
        let mut text = PWSTR::null();
        // SAFETY: the descriptor owns the SID and we free the returned
        // string once after copying it, including on a decoding failure.
        unsafe {
            ConvertSidToStringSidW(sid, &mut text)?;
            let value = text.to_string();
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            Ok(super::OwnerSid(value.map_err(|_| io::ErrorKind::InvalidData)?))
        }
    }

    // The owning SID can have implicit rights as well as explicit
    // OWNER RIGHTS entries. A matching ACL alone is not sufficient.
    fn owner(&self) -> io::Result<Option<PSID>> {
        let mut id = PSID::default();
        let mut defaulted = false.into();
        // SAFETY: the SID borrows this descriptor, which is held for all uses.
        unsafe { GetSecurityDescriptorOwner(self.0, &mut id, &mut defaulted)? };
        Ok((!id.0.is_null()).then_some(id))
    }

    fn same_owner(&self, other: &Self) -> io::Result<()> {
        // Only a creation template (never a captured file) omits the owner.
        let Some(expected) = self.owner()? else { return Ok(()) };
        let actual = other.owner()?.ok_or(io::ErrorKind::InvalidData)?;
        // SAFETY: both descriptors own their respective SIDs throughout.
        unsafe { EqualSid(expected, actual) }
            .map_err(|_| io::Error::other("無法保留檔案擁有者，請另存新檔"))
    }

    pub(super) fn require(&self, file: &File) -> io::Result<()> {
        self.require_as(file, self)
    }

    /// As `require`, with the owner to expect taken from `owner`.
    pub(super) fn require_as(&self, file: &File, owner: &Self) -> io::Result<()> {
        let actual = Self::of(file)?;
        owner.same_owner(&actual)?;
        self.same_labels(&actual)?;
        if self.text()? == actual.text()? {
            Ok(())
        } else {
            Err(io::Error::other("無法確認檔案的存取權限與原先一致"))
        }
    }

    /// Whether an OWNER RIGHTS entry (S-1-3-4) applies, so that another
    /// owner would get different rights from the same list.
    fn limits_owner(&self) -> io::Result<bool> {
        owner_rights(&self.text()?)
    }

    /// Whether the owner is this process's user or its default owner.
    fn owned_by_me(&self) -> io::Result<bool> {
        let Some(owner) = self.owner()? else { return Ok(false) };
        let mut token = HANDLE::default();
        // SAFETY: the pseudo handle needs no closing; the output is live.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
        // SAFETY: the handle was just opened and nothing else owns it.
        let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
        for class in [TokenUser, TokenOwner] {
            let mut data = [0u64; 32];
            let mut used = 0;
            // SAFETY: an aligned buffer of the stated size, larger than
            // either structure with the longest SID.
            unsafe {
                GetTokenInformation(HANDLE(token.as_raw_handle()), class, Some(data.as_mut_ptr().cast()), std::mem::size_of_val(&data) as u32, &mut used)
            }?;
            // SAFETY: TOKEN_USER and TOKEN_OWNER both start with a PSID,
            // which points into `data`.
            let sid = unsafe { *data.as_ptr().cast::<PSID>() };
            // SAFETY: both SIDs are alive here.
            if unsafe { EqualSid(sid, owner) }.is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Gives the file this owner, if the system lets the current user.
    fn give_owner(&self, file: &File) -> io::Result<()> {
        #[cfg(test)]
        if super::tests::KEEP_OWNER.get() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // A second handle, so that no ordinary save depends on this right.
        // SAFETY: the file is open. Asking for no access to data, the new
        // handle does not conflict with the first one's sharing mode.
        let handle = unsafe {
            ReOpenFile(HANDLE(file.as_raw_handle()), WRITE_OWNER.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, FILE_FLAGS_AND_ATTRIBUTES(0))
        }?;
        // SAFETY: the handle was just opened and nothing else owns it.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        // SAFETY: the handle and the owned descriptor live through the call.
        unsafe { SetKernelObjectSecurity(HANDLE(handle.as_raw_handle()), OWNER_SECURITY_INFORMATION, self.0) }?;
        Ok(())
    }

    fn control(&self) -> io::Result<u16> {
        let (mut control, mut revision) = (0, 0);
        // SAFETY: the descriptor is owned and both outputs are live.
        unsafe { GetSecurityDescriptorControl(self.0, &mut control, &mut revision) }?;
        Ok(control)
    }

    // The returned pointer borrows the descriptor; never free it separately.
    fn dacl(&self) -> io::Result<*mut ACL> {
        let mut acl = std::ptr::null_mut();
        let (mut present, mut defaulted) = (false.into(), false.into());
        // SAFETY: the descriptor owns the list and all outputs are live.
        unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted) }?;
        if !present.as_bool() || acl.is_null() {
            return Err(io::Error::other("無法確認原檔的存取權限"));
        }
        Ok(acl)
    }

    /// Writes this access list as it is, inherited entries included.
    /// SetSecurityInfo would instead replace those with what the folder
    /// gives now, which changes the access of a file that was moved.
    /// SetKernelObjectSecurity stores the descriptor without computing
    /// inheritance; the auto-inherited mark is kept only when requested
    /// with SE_DACL_AUTO_INHERIT_REQ (SECURITY_DESCRIPTOR_CONTROL).
    fn write_list(&self, file: &File) -> io::Result<()> {
        let acl = self.dacl()?;
        let control = self.control()?;
        let protected = SECURITY_DESCRIPTOR_CONTROL(control & SE_DACL_PROTECTED.0);
        let inherited = if control & SE_DACL_AUTO_INHERITED.0 != 0 {
            SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ
        } else {
            SECURITY_DESCRIPTOR_CONTROL(0)
        };
        let mut built = SECURITY_DESCRIPTOR::default();
        let built = PSECURITY_DESCRIPTOR(std::ptr::from_mut(&mut built).cast());
        // SAFETY: `built` and the ACL, which `self` owns, outlive the
        // synchronous calls. The file is open with WRITE_DAC.
        unsafe {
            InitializeSecurityDescriptor(built, SECURITY_DESCRIPTOR_REVISION)?;
            SetSecurityDescriptorDacl(built, true, Some(acl), false)?;
            SetSecurityDescriptorControl(built, SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ, protected | inherited)?;
            SetKernelObjectSecurity(HANDLE(file.as_raw_handle()), DACL_SECURITY_INFORMATION, built)?;
        }
        Ok(())
    }

    /// Gives a new file the original's owner and access list. A different
    /// owner stays only if `accept` says the person agreed to it.
    pub(super) fn copy_to(&self, file: &File, accept: bool) -> io::Result<Owned> {
        let mut actual = Self::of(file)?;
        self.same_labels(&actual)?;
        if self.same_owner(&actual).is_err() {
            // Whether it worked is read back rather than assumed.
            let _ = self.give_owner(file);
            actual = Self::of(file)?;
        }
        self.copy_list(file, actual, accept)
    }

    fn copy_list(&self, file: &File, actual: Self, accept: bool) -> io::Result<Owned> {
        let mine = self.same_owner(&actual).is_err();
        if mine {
            if self.limits_owner()? {
                return Err(io::Error::other("無法保留檔案擁有者，而且這個檔案限制了擁有者的權限，換擁有者會改變實際權限。請另存新檔"));
            }
            if !accept {
                return Ok(Owned::Ask);
            }
            if !actual.owned_by_me()? {
                return Err(io::Error::other("無法確認新檔的擁有者是您。請另存新檔"));
            }
        }
        let same = actual.text()? == self.text()?;
        if !same {
            self.write_list(file)?;
        } else if (actual.control()? ^ self.control()?) & SE_DACL_AUTO_INHERITED.0 != 0 {
            // Only the mark differs, which must not stop a save.
            let _ = self.write_list(file);
        }
        if mine {
            // Keep the very descriptor checked by owned_by_me. Later
            // reads must verify that owner, never supply a new baseline.
            self.require_as(file, &actual)?;
            Ok(Owned::Mine(actual))
        } else {
            self.require(file)?;
            Ok(Owned::Original)
        }
    }
}

/// Owner and access list of a file, with every flag.
#[cfg(test)]
fn described(p: &std::path::Path, what: OBJECT_SECURITY_INFORMATION) -> io::Result<String> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().access_mode(windows::Win32::Storage::FileSystem::READ_CONTROL.0).open(p)?;
    Descriptor::of(&file)?.serialize(what)
}
#[cfg(test)]
pub(super) fn owner_of(p: &std::path::Path) -> io::Result<String> {
    described(p, OWNER_SECURITY_INFORMATION)
}
#[cfg(test)]
pub(super) fn sddl(p: &std::path::Path) -> io::Result<String> {
    described(p, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_access_lists_do_not_hide_different_integrity_labels_or_policies() {
        let normal = Descriptor::parse("O:SYD:(A;;FA;;;SY)").unwrap();
        let low = Descriptor::parse("O:SYD:(A;;FA;;;SY)S:(ML;;NW;;;LW)").unwrap();
        let high = Descriptor::parse("O:SYD:(A;;FA;;;SY)S:(ML;;NW;;;HI)").unwrap();
        let policy = Descriptor::parse("O:SYD:(A;;FA;;;SY)S:(ML;;NRNW;;;HI)").unwrap();
        for other in [&normal, &low, &policy] {
            assert_eq!(high.text().unwrap(), other.text().unwrap());
            assert!(high.same_labels(other).is_err());
        }
        normal.same_labels(&normal).unwrap();
        low.same_labels(&low).unwrap();
        high.same_labels(&high).unwrap();
    }

    #[test]
    fn a_dynamic_access_policy_cannot_be_discarded_as_an_empty_label_list() {
        use windows::Win32::System::SystemServices::{
            SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE, SYSTEM_SCOPED_POLICY_ID_ACE_TYPE,
        };
        for kind in [SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE, SYSTEM_SCOPED_POLICY_ID_ACE_TYPE] {
            assert!(require_supported_policy(kind).unwrap_err().to_string().contains("另存新檔"));
        }
        assert!(FILE_ACCESS.contains(ATTRIBUTE_SECURITY_INFORMATION | SCOPE_SECURITY_INFORMATION));
        assert!(!FILE_ACCESS.contains(SACL_SECURITY_INFORMATION));
    }

    #[test]
    fn mandatory_labels_are_read_independently_of_audit_entries() {
        let first = Descriptor::parse("O:SYS:(ML;;NW;;;LW)").unwrap();
        let second = Descriptor::parse("O:SYS:(ML;;NW;;;S-1-16-4096)").unwrap();
        assert_eq!(first.labels().unwrap().len(), 1);
        first.same_labels(&second).unwrap();
        assert!(Descriptor::parse("O:SY").unwrap().labels().unwrap().is_empty());
        // A nonempty list we did not request must not count as "no label".
        let audit = Descriptor::parse("O:SYS:(AU;SA;FA;;;SY)").unwrap();
        assert!(audit.labels().is_err());
    }

    #[test]
    fn an_empty_acl_keeps_protection_but_not_inheritance_history() {
        for (source, normalized) in [
            ("D:", "D:"), ("D:AI", "D:"), ("D:P", "D:P"), ("D:PAI", "D:P"),
        ] {
            assert_eq!(Descriptor::parse(source).unwrap().text().unwrap(), normalized);
        }
        // The absence of a list must never pass for zero entries.
        let absent = Descriptor::parse("O:SY").unwrap();
        assert!(absent.text().is_err());
        let null = Descriptor::parse("D:NO_ACCESS_CONTROL").unwrap();
        assert!(null.text().is_err());
    }

    #[test]
    fn copying_an_empty_protected_acl_preserves_the_control_bit() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_GENERIC_WRITE, READ_CONTROL, WRITE_DAC};
        let area = crate::session::tests::Area::new();
        let file = std::fs::OpenOptions::new()
            .create_new(true).write(true)
            .access_mode((FILE_GENERIC_WRITE | READ_CONTROL | WRITE_DAC | DELETE).0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(area.0.join("empty-acl")).unwrap();
        let empty = Descriptor::parse("D:P").unwrap();
        assert!(matches!(empty.copy_to(&file, false).unwrap(), Owned::Original));
        assert_eq!(Descriptor::of(&file).unwrap().text().unwrap(), "D:P");
        assert!(Descriptor::parse("D:").unwrap().require(&file).is_err());
        empty.require(&file).unwrap();
    }

    #[test]
    fn consent_retains_the_exact_owner_snapshot_checked_after_an_unsuccessful_transfer() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("new");
        std::fs::write(&path, b"unchanged").unwrap();
        let file = File::open(&path).unwrap();
        let observed = || Descriptor::of(&file).unwrap();
        // Use the real list with a synthetic owner in memory. No owner
        // transfer or change of permissions is needed for this test.
        let list = described(&path, DACL_SECURITY_INFORMATION).unwrap();
        let other = Descriptor::parse(&format!("O:S-1-5-21-1-2-3-4{list}")).unwrap();
        let restricted = Descriptor::parse("O:S-1-5-21-1-2-3-4D:P(A;;FA;;;OW)").unwrap();
        let stranger = Descriptor::parse(&format!("O:S-1-5-21-1-2-3-5{list}")).unwrap();
        assert!(matches!(other.copy_list(&file, observed(), false).unwrap(), Owned::Ask));
        assert!(restricted.copy_list(&file, observed(), true).is_err_and(|e| e.to_string().contains("限制了擁有者的權限")));
        assert!(other.copy_list(&file, stranger, true).is_err_and(|e| e.to_string().contains("無法確認新檔的擁有者")));

        let checked = observed();
        let snapshot = checked.0;
        let Owned::Mine(owner) = other.copy_list(&file, checked, true).unwrap() else {
            panic!("expected the accepted owner");
        };
        // Comparing SIDs alone would miss an unchecked second read of the file.
        assert!(owner.0 == snapshot);
        other.require_as(&file, &owner).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"unchanged");
    }

    #[test]
    fn owner_rights_entries_are_found_wherever_they_stand() {
        for with in ["O:SYD:P(A;;FA;;;OW)", "O:SYD:(D;;FA;;;S-1-3-4)(A;;FA;;;SY)", "O:SYD:(A;;FA;;;SY)(A;ID;FR;;;OW)"] {
            assert!(Descriptor::parse(with).unwrap().limits_owner().unwrap(), "{with}");
        }
        for without in ["O:SYD:P(A;;FA;;;SY)(A;;FA;;;CO)", "O:SYD:"] {
            assert!(!Descriptor::parse(without).unwrap().limits_owner().unwrap(), "{without}");
        }
    }

    #[test]
    fn conditional_ace_text_is_never_interpreted_as_an_owner_rights_trustee() {
        for (trustee, expected) in [("OW", true), ("SY", false)] {
            let sddl = format!(r#"D:(XA;;FR;;;{trustee};(@User.Note == "(a;b;c;d;e;OW;f)"))"#);
            assert_eq!(Descriptor::parse(&sddl).unwrap().limits_owner().unwrap(), expected);
        }
    }

    #[test]
    fn only_complete_trustee_fields_count_across_conditional_entries() {
        let condition = r#"D:(XA;;FR;;;SY;(@User.Note == "a;b;c;d;e;OW;f()"))"#;
        assert!(!owner_rights(condition).unwrap());
        assert!(owner_rights(&format!("{condition}(D;;FR;;;OW)")).unwrap());
        for bad in ["D:(A;;FR;)(A;;FR;;;SY)", "D:(A;;FR;;;)", "D:(A;;FR;;;SY", "D:)"] {
            assert!(owner_rights(bad).is_err());
        }
    }

    #[test]
    fn malformed_mandatory_label_shapes_are_not_accepted() {
        let high = Descriptor::parse("O:SYS:(ML;;NW;;;HI)").unwrap();
        let label = || high.labels().unwrap().pop().unwrap();
        let mut wrong = label();
        wrong.header.AceSize -= 4;
        assert!(!wrong.valid());
        let mut wrong = label();
        wrong.sid.SubAuthorityCount = 2;
        assert!(!wrong.valid());
        let mut wrong = label();
        wrong.sid.IdentifierAuthority = SECURITY_CREATOR_SID_AUTHORITY;
        assert!(!wrong.valid());
    }

    #[test]
    fn inheritance_history_alone_is_best_effort_on_a_readonly_handle() {
        let area = crate::session::tests::Area::new();
        let file = File::create_new(area.0.join("test")).unwrap();
        let observed = Descriptor::of(&file).unwrap();
        let text = observed.serialize(DACL_SECURITY_INFORMATION).unwrap();
        let control = observed.control().unwrap();
        let protection = if control & SE_DACL_PROTECTED.0 != 0 { "P" } else { "" };
        let history = if control & SE_DACL_AUTO_INHERITED.0 == 0 { "AI" } else { "" };
        let entries = &text[text.find('(').unwrap()..];
        let source = Descriptor::parse(&format!("D:{protection}{history}{entries}")).unwrap();
        assert_eq!(observed.text().unwrap(), source.text().unwrap());
        assert_ne!((control ^ source.control().unwrap()) & SE_DACL_AUTO_INHERITED.0, 0);
        assert!(source.write_list(&file).is_err());
        assert!(matches!(source.copy_list(&file, observed, false).unwrap(), Owned::Original));
    }

    #[test]
    fn identical_owner_rights_entries_do_not_make_a_different_owner_safe() {
        // Standard well-known SIDs in memory only, without changing ownership.
        let system = Descriptor::parse("O:SYD:P(A;;FA;;;OW)").unwrap();
        let group = Descriptor::parse("O:BAD:P(A;;FA;;;OW)").unwrap();
        assert_eq!(system.text().unwrap(), group.text().unwrap());
        assert!(system.same_owner(&system).is_ok());
        assert!(system.same_owner(&group).is_err());
        assert!(group.same_owner(&system).is_err());
    }
}
