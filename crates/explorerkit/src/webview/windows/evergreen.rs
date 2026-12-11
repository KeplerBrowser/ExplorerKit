use std::{io, mem::size_of_val, path::Path, process::Command};

use ::windows::{
    core::w,
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
            ERROR_UNSUPPORTED_TYPE,
        },
        System::Registry::{
            RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS,
            RRF_NOEXPAND, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
        },
    },
};

/// Ensures the calling user has a registered Evergreen WebView2 Runtime.
///
/// Call on a worker thread before creating the first WebView2 view. If Evergreen
/// is missing, this blocks while Microsoft's bootstrapper downloads the runtime.
/// Supply the absolute path to a trusted local copy of Microsoft's official
/// bootstrapper. Your app chooses how to obtain it. This function only accesses
/// the file when installation is needed.
/// The bootstrapper inherits the caller's privileges.
///
/// Returns an error if detection fails, the installer cannot run or exits
/// unsuccessfully, or the runtime is still missing after the installer exits.
pub fn ensure_webview2_runtime(bootstrapper: &Path) -> io::Result<()> {
    if is_webview2_runtime_installed()? {
        return Ok(());
    }
    if !bootstrapper.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the WebView2 bootstrapper path must be absolute",
        ));
    }
    let status = Command::new(bootstrapper)
        .args(["/silent", "/install"])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("WebView2 bootstrapper {status}")));
    }
    if !is_webview2_runtime_installed()? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "WebView2 Evergreen is still missing after installation",
        ));
    }
    Ok(())
}

/// Reports whether Evergreen WebView2 is registered for this machine or user.
///
/// This query only reads the Windows registry. Missing and invalid versions do not
/// establish presence. The query returns an error if a
/// registry read fails and the other scope does not confirm an installation.
/// Use this before deciding whether to obtain a local copy of the bootstrapper
/// for [`ensure_webview2_runtime`].
pub fn is_webview2_runtime_installed() -> io::Result<bool> {
    let machine = registered_in(HKEY_LOCAL_MACHINE, RRF_SUBKEY_WOW6432KEY);
    if matches!(machine, Ok(true)) {
        return Ok(true);
    }
    match registered_in(HKEY_CURRENT_USER, REG_ROUTINE_FLAGS::default()) {
        Ok(true) => Ok(true),
        Ok(false) => machine,
        Err(error) => Err(error),
    }
}

fn registered_in(root: HKEY, view: REG_ROUTINE_FLAGS) -> io::Result<bool> {
    // Four decimal version components and their separators fit in this buffer.
    let mut version = [0u16; 64];
    let mut bytes = size_of_val(&version) as u32;
    // Both strings are static, and bytes bounds the writable UTF-16 buffer.
    let status = unsafe {
        RegGetValueW(
            root,
            w!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"),
            w!("pv"),
            view | RRF_RT_REG_SZ | RRF_NOEXPAND,
            None,
            Some(version.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    match status {
        ERROR_SUCCESS => {
            let value = &version[..bytes as usize / 2];
            Ok(value
                .strip_suffix(&[0])
                .is_some_and(|value| valid_version(&String::from_utf16_lossy(value))))
        }
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_UNSUPPORTED_TYPE | ERROR_MORE_DATA => {
            Ok(false)
        }
        error => Err(io::Error::from_raw_os_error(error.0 as i32)),
    }
}

fn valid_version(value: &str) -> bool {
    let mut parts = value.split('.');
    let mut nonzero = false;
    for _ in 0..4 {
        let Some(part) = parts.next() else {
            return false;
        };
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        let Ok(number) = part.parse::<u16>() else {
            return false;
        };
        nonzero |= number != 0;
    }
    parts.next().is_none() && nonzero
}

#[cfg(test)]
mod tests {
    use super::valid_version;

    #[test]
    fn evergreen_requires_a_positive_four_part_version() {
        for value in ["0.0.0.1", "158.0.4370.61"] {
            assert!(valid_version(value), "{value}");
        }
        for value in [
            "",
            "0.0.0.0",
            "158",
            "1.2.3.4.5",
            "1..2.3",
            "1.0.0.+1",
            "beta",
        ] {
            assert!(!valid_version(value), "{value}");
        }
    }
}
