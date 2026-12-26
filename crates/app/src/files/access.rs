//! Save-time access checks are tied to handles, not mutable path names.
use super::wide;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;

pub(super) struct Descriptor(PSECURITY_DESCRIPTOR);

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
                DACL_SECURITY_INFORMATION,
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
        Ok(Self(sd))
    }

    /// Windows creates the empty EFS destination by name. Restrict that
    /// brief handoff to its owner and the system, ignoring folder inheritance.
    pub(super) fn private() -> io::Result<Self> {
        let name = wide("D:P(A;;FA;;;OW)(A;;FA;;;SY)");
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
        let mut t = PWSTR::null();
        // SAFETY: the descriptor is owned and the returned allocation is
        // freed once, even if decoding its string fails.
        let s = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(self.0, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut t, None)?;
            let decoded = t.to_string();
            let _ = LocalFree(Some(HLOCAL(t.0.cast())));
            decoded.map_err(|_| io::ErrorKind::InvalidData)?
        };
        let (flags, list) = s.split_at(s.find('(').unwrap_or(s.len()));
        if !flags.starts_with("D:") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if list.is_empty() {
            return Ok(s); // Null and empty DACLs have opposite meanings.
        }
        Ok(format!("{}{list}", if flags.contains('P') { "P" } else { "" }))
    }

    pub(super) fn require(&self, file: &File) -> io::Result<()> {
        if self.text()? == Self::of(file)?.text()? {
            Ok(())
        } else {
            Err(io::Error::other("無法確認檔案的存取權限與原先一致"))
        }
    }

    pub(super) fn copy_to(&self, file: &File) -> io::Result<()> {
        let want = self.text()?;
        if Self::of(file)?.text()? == want {
            return Ok(());
        }
        let protection =
            if want.starts_with('P') { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
        let mut acl = std::ptr::null_mut();
        let (mut present, mut defaulted) = (false.into(), false.into());
        // SAFETY: the source owns the returned ACL pointer until the
        // synchronous SetSecurityInfo call finishes. The target is a file.
        let e = unsafe {
            GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted)?;
            if !present.as_bool() || acl.is_null() {
                return Err(io::Error::other("無法確認原檔的存取權限"));
            }
            SetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | protection,
                None,
                None,
                Some(acl),
                None,
            )
        };
        if e.is_err() {
            return Err(io::Error::from_raw_os_error(e.0 as i32));
        }
        self.require(file)
    }
}
