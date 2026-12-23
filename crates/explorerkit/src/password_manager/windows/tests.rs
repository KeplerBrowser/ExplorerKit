use super::super::{Login, Uuid};
use super::*;
use crate::site_data::WebsiteStoreId;
use std::fs;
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
            Verification::Simulated(allow),
        )
    };
    let origin = "https://fixture.test";
    let vault = open("app", 7, origin, true);
    assert!(vault.authorized_read().unwrap().accounts.is_empty());
    let record = Snapshot {
        revision: Uuid::new_v4(),
        accounts: vec![Login {
            label: "synthetic-user".into(),
            password: Zeroizing::new("synthetic-secret".into()),
        }],
    };
    vault.seed(&record);
    let saved = fs::read(&vault.path).unwrap();
    assert!(matches!(
        open("app", 7, origin, false).authorized_read(),
        Err(Error::Unavailable)
    ));
    assert!(fs::read(&vault.path).unwrap() == saved);
    let reopened = open("app", 7, origin, true).authorized_read().unwrap();
    assert_eq!(reopened.revision, record.revision);
    assert!(reopened.accounts[0].password == record.accounts[0].password);
    for other in [
        open("app", 8, origin, true),
        open("app", 7, "https://fixture.test:8443", true),
        open("another", 7, origin, true),
    ] {
        assert!(other.authorized_read().unwrap().accounts.is_empty());
        fs::write(&other.path, &saved).unwrap();
        assert!(other.authorized_read().is_err());
    }
    for bad in [
        vec![],
        saved[..saved.len() / 2].to_vec(),
        vec![1; MAX_PROTECTED as usize + 1],
    ] {
        fs::write(&vault.path, bad).unwrap();
        assert!(vault.authorized_read().is_err());
    }
    fs::write(&vault.path, saved).unwrap();
    assert_eq!(vault.authorized_read().unwrap().revision, record.revision);
    let invalid = WindowsVault::open(
        directory.path(),
        "app",
        &Scope::new(WebsiteStoreId::try_from([7; 16]).unwrap(), origin).unwrap(),
        Verification::Interactive(::windows::Win32::Foundation::HWND::default()),
    );
    assert!(invalid.authorized_read().is_err());
}
