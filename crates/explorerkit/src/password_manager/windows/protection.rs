//! The only plaintext handled here is the private manager's bounded payload.
//! Match the vault identity on both operations. Never use machine scope.

use super::{Error, Snapshot, MAX_PROTECTED};
use ::windows::Win32::{
    Foundation::{LocalFree, HLOCAL},
    Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
};
use zeroize::Zeroize;

fn input(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB, Error> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| Error::Unavailable)?,
        // Both APIs treat the input and additional entropy as read-only.
        pbData: bytes.as_ptr().cast_mut(),
    })
}

// Only wrap successfully returned, OS-owned outputs.
struct Output(CRYPT_INTEGER_BLOB);

impl Output {
    fn bytes(&self) -> Result<&[u8], Error> {
        if self.0.pbData.is_null() || self.0.cbData == 0 || u64::from(self.0.cbData) > MAX_PROTECTED
        {
            return Err(Error::Unavailable);
        }
        // SAFETY: DPAPI initialized cbData bytes and this owner frees them.
        Ok(unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: Sole owner of the allocation returned by DPAPI.
            unsafe {
                std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                let _ = LocalFree(Some(HLOCAL(self.0.pbData.cast())));
            }
        }
    }
}

#[cfg(test)]
use ::windows::{core::PCWSTR, Win32::Security::Cryptography::CryptProtectData};
#[cfg(test)]
pub(super) fn seal(snapshot: &Snapshot, binding: &[u8; 32]) -> Result<Vec<u8>, Error> {
    let bytes = snapshot.encode()?;
    let mut result = CRYPT_INTEGER_BLOB::default();
    // SAFETY: Both inputs live through the synchronous call. The returned
    // allocation is owned by Output as soon as the call succeeds.
    unsafe {
        CryptProtectData(
            &input(&bytes)?,
            PCWSTR::null(),
            Some(&input(binding)?),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut result,
        )
    }
    .map_err(|_| Error::Unavailable)?;
    Ok(Output(result).bytes()?.to_vec())
}

pub(super) fn open(bytes: &[u8], binding: &[u8; 32]) -> Result<Snapshot, Error> {
    let mut result = CRYPT_INTEGER_BLOB::default();
    // SAFETY: Both inputs live through the call. Decode in place so there
    // is no intermediate plaintext Vec, including on the error path.
    unsafe {
        CryptUnprotectData(
            &input(bytes)?,
            None,
            Some(&input(binding)?),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut result,
        )
    }
    .map_err(|_| Error::Unavailable)?;
    Snapshot::decode(Output(result).bytes()?)
}
