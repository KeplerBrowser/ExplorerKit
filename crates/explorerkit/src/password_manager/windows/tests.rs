use super::*;
use crate::site_data::WebsiteStoreId;
use ::windows::Security::Credentials::UI::UserConsentVerificationResult as Code;
use std::fs;
use verification::Prompt;
use zeroize::Zeroizing;

#[test]
fn verify_before_reading_and_reject_damaged_or_misplaced_records() {
    let directory = tempfile::tempdir().unwrap();
    let open = |app: &str, store: u8, url: &str, allow: bool| {
        let scope = Scope::new(WebsiteStoreId::try_from([store; 16]).unwrap(), url).unwrap();
        WindowsVault::open(
            directory.path(),
            app,
            &scope,
            Verification::Simulated(std::sync::Arc::new(move |_| {
                if allow {
                    Code::Verified
                } else {
                    Code::Canceled
                }
            })),
        )
    };
    let origin = "https://fixture.test";
    let vault = open("app", 7, origin, true);
    assert!(vault
        .authorized_read(ReadAuth::Verify, &|| Ok(()))
        .unwrap()
        .accounts
        .is_empty());
    let add = |records: &mut Vec<Login>| {
        records.push(Login {
            label: "synthetic-user".into(),
            password: Zeroizing::new("synthetic-secret".into()),
        });
        Ok(())
    };
    assert_eq!(
        open("app", 7, origin, false).change(Uuid::nil(), add, || Ok(())),
        Err(Error::Unavailable)
    );
    assert!(!vault.path.exists());
    vault.change(Uuid::nil(), add, || Ok(())).unwrap();
    let record = vault.authorized_read(ReadAuth::Verify, &|| Ok(())).unwrap();
    assert!(!record.revision.is_nil());
    let saved = fs::read(&vault.path).unwrap();
    let clear = |accounts: &mut Vec<Login>| {
        accounts.clear();
        Ok(())
    };
    // At the commit point a competing writer must still be excluded.
    // Cancelling here must leave the original file intact.
    let changing = std::cell::Cell::new(false);
    assert_eq!(
        vault.change(
            record.revision,
            |accounts| {
                changing.set(true);
                clear(accounts)
            },
            || {
                if !changing.get() {
                    return Ok(());
                }
                let other = open("app", 7, origin, true);
                assert_eq!(
                    other.change(record.revision, clear, || Ok(())),
                    Err(Error::Unavailable)
                );
                Err(Error::Stale)
            }
        ),
        Err(Error::Stale)
    );
    // Permit reads but deny Windows permission to replace the file.
    let held = File::options()
        .read(true)
        .share_mode(1)
        .open(&vault.path)
        .unwrap();
    assert_eq!(
        vault.change(record.revision, clear, || Ok(())),
        Err(Error::Unavailable)
    );
    drop(held);
    assert_eq!(
        open("app", 7, origin, false).change(record.revision, clear, || Ok(())),
        Err(Error::Unavailable)
    );
    assert!(matches!(
        open("app", 7, origin, false).authorized_read(ReadAuth::Verify, &|| Ok(())),
        Err(Error::Unavailable)
    ));
    assert!(fs::read(&vault.path).unwrap() == saved);
    let reopened = open("app", 7, origin, true)
        .authorized_read(ReadAuth::Verify, &|| Ok(()))
        .unwrap();
    assert_eq!(reopened.revision, record.revision);
    assert!(reopened.accounts[0].password.as_str() == "synthetic-secret");
    for other in [
        open("app", 8, origin, true),
        open("app", 7, "https://fixture.test:8443", true),
        open("another", 7, origin, true),
    ] {
        assert!(other
            .authorized_read(ReadAuth::Verify, &|| Ok(()))
            .unwrap()
            .accounts
            .is_empty());
        fs::write(&other.path, &saved).unwrap();
        assert!(other.authorized_read(ReadAuth::Verify, &|| Ok(())).is_err());
    }
    for bad in [
        vec![],
        saved[..saved.len() / 2].to_vec(),
        vec![1; MAX_PROTECTED as usize + 1],
    ] {
        fs::write(&vault.path, bad).unwrap();
        assert!(vault.authorized_read(ReadAuth::Verify, &|| Ok(())).is_err());
        assert!(vault.change(record.revision, clear, || Ok(())).is_err());
    }
    fs::write(&vault.path, saved).unwrap();
    assert_eq!(
        vault
            .authorized_read(ReadAuth::Verify, &|| Ok(()))
            .unwrap()
            .revision,
        record.revision
    );
    let invalid = WindowsVault::open(
        directory.path(),
        "app",
        &Scope::new(WebsiteStoreId::try_from([7; 16]).unwrap(), origin).unwrap(),
        Verification::Interactive(::windows::Win32::Foundation::HWND::default()),
    );
    assert!(invalid
        .authorized_read(ReadAuth::Verify, &|| Ok(()))
        .is_err());
}

#[test]
fn windows_sign_in_is_only_offered_once_when_hello_is_unavailable() {
    use std::sync::{Arc, Mutex};
    for (result, fallback) in [
        (Code::Verified, false),
        (Code::Canceled, false),
        (Code::RetriesExhausted, false),
        (Code::DeviceBusy, false),
        (Code(99), false),
        (Code::DeviceNotPresent, true),
        (Code::NotConfiguredForUser, true),
        (Code::DisabledByPolicy, true),
    ] {
        for answer in [Code::Verified, Code::Canceled, Code::DeviceNotPresent] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let log = calls.clone();
            let verification = Verification::Simulated(Arc::new(move |prompt| {
                log.lock().unwrap().push(prompt);
                match prompt {
                    Prompt::Hello => result,
                    Prompt::SignIn => answer,
                }
            }));
            assert_eq!(
                verification.require(&|| Ok(())).is_ok(),
                result == Code::Verified || (fallback && answer == Code::Verified)
            );
            let expected = if fallback {
                vec![Prompt::Hello, Prompt::SignIn]
            } else {
                vec![Prompt::Hello]
            };
            assert_eq!(*calls.lock().unwrap(), expected);
        }
    }
}
