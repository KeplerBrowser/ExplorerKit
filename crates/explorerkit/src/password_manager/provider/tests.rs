use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

const ORIGIN: &str = "https://fixture.test";

fn scope() -> Scope {
    Scope::new(WebsiteStoreId::try_from([7; 16]).unwrap(), ORIGIN).unwrap()
}

#[derive(Default)]
pub(crate) struct Custom {
    records: Mutex<Option<PasswordRecords>>,
    pub(crate) deny: AtomicBool,
}

#[cfg(feature = "password-autosave")]
impl Custom {
    pub(crate) fn revise(&self) {
        self.records.lock().unwrap().as_mut().unwrap().0.revision = Uuid::new_v4();
    }
}

impl PasswordProvider for Custom {
    fn id(&self) -> &str {
        "fixture"
    }

    fn load(&self, store: WebsiteStoreId, origin: &str) -> Result<Option<PasswordRecords>, Error> {
        assert_eq!(store, scope().store);
        assert!(origin == ORIGIN);
        if self.deny.load(Ordering::SeqCst) {
            return Err(Error::Unavailable);
        }
        let guard = self.records.lock().unwrap();
        guard
            .as_ref()
            .map(|data| {
                PasswordRecords::from_accounts(
                    data.0.revision.into_bytes(),
                    data.0
                        .accounts
                        .iter()
                        .map(|a| (a.label.clone(), a.password.clone())),
                )
            })
            .transpose()
    }
}

#[cfg(feature = "password-autosave")]
pub(crate) fn empty_profile(directory: &Path, custom: Option<Arc<Custom>>) -> PasswordProfile {
    if let Some(provider) = custom {
        return PasswordProfile::with_provider(scope().store, directory, provider).unwrap();
    }
    let profile = PasswordProfile::new(scope().store, directory).unwrap();
    profile.0.simulate_verification.set(true);
    profile
}

#[cfg(feature = "password-autosave")]
pub(crate) fn seed(profile: &PasswordProfile, custom: Option<&Custom>, label: &str, secret: &str) {
    let records = PasswordRecords::from_accounts(
        Uuid::new_v4().into_bytes(),
        [
            ("other".to_owned(), Zeroizing::new("other".to_owned())),
            (label.to_owned(), Zeroizing::new(secret.to_owned())),
        ],
    )
    .unwrap();
    if let Some(provider) = custom {
        *provider.records.lock().unwrap() = Some(records);
        return;
    }
    let storage = &profile.0.storage;
    let root = storage.directory.parent().unwrap().parent().unwrap();
    let reopened = PasswordProfile::new(scope().store, root).unwrap();
    Access {
        storage: reopened.0.storage.clone(),
        scope: scope(),
        window: 0,
        simulate_verification: true,
    }
    .native()
    .seed(&records.0);
}

#[cfg(feature = "password-autosave")]
pub(crate) fn owner_window(profile: &PasswordProfile, view: WebViewHandle) -> isize {
    profile.attached(view).unwrap().target.window
}

#[test]
fn reject_ambiguous_or_unversioned_accounts() {
    let pair = || ("same".to_owned(), Zeroizing::new("test".to_owned()));
    for (revision, entries) in [([0; 16], vec![pair()]), ([1; 16], vec![pair(), pair()])] {
        assert!(matches!(
            PasswordRecords::from_accounts(revision, entries),
            Err(Error::Conflict)
        ));
    }
}

#[test]
fn no_implicit_switch_or_recovery_when_metadata_is_lost() {
    let root = tempfile::tempdir().unwrap();
    let store = scope().store;
    let custom = Arc::new(Custom::default());
    let builtin = PasswordProfile::new(store, root.path()).unwrap();
    assert!(PasswordProfile::new(store, root.path()).is_ok());
    assert!(matches!(
        PasswordProfile::with_provider(store, root.path(), custom.clone()),
        Err(Error::Conflict)
    ));
    let other = WebsiteStoreId::try_from([8; 16]).unwrap();
    PasswordProfile::with_provider(other, root.path(), custom.clone()).unwrap();
    assert!(PasswordProfile::with_provider(other, root.path(), custom).is_ok());
    assert!(matches!(
        PasswordProfile::new(other, root.path()),
        Err(Error::Conflict)
    ));
    let file = builtin.0.storage.directory.join("owner");
    fs::write(&file, b"broken").unwrap();
    assert_eq!(builtin.0.storage.check(), Err(Error::Conflict));
    assert!(matches!(
        PasswordProfile::new(store, root.path()),
        Err(Error::Conflict)
    ));
    fs::remove_file(file).unwrap();
    assert!(matches!(
        PasswordProfile::new(store, root.path()),
        Err(Error::Conflict)
    ));
}
