pub(crate) use super::super::windows::verification::Prompt;
use super::*;
use ::windows::Security::Credentials::UI::UserConsentVerificationResult as Code;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::{
    future::Future,
    num::NonZeroIsize,
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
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

pub(crate) fn simulate_verification(profile: &PasswordProfile) {
    profile
        .0
        .simulate_verification
        .replace(Some(Arc::new(|_| Code::Verified)));
}

fn wait<T>(future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            return result;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(feature = "password-autosave")]
#[derive(Default)]
pub(crate) struct Prompts {
    seen: Mutex<Vec<Prompt>>,
    cancel: Mutex<Option<Prompt>>,
}

#[cfg(feature = "password-autosave")]
impl Prompts {
    pub(crate) fn install(profile: &PasswordProfile) -> Arc<Self> {
        let prompts = Arc::new(Self::default());
        let log = prompts.clone();
        profile
            .0
            .simulate_verification
            .replace(Some(Arc::new(move |prompt| {
                log.seen.lock().unwrap().push(prompt);
                let mut cancel = log.cancel.lock().unwrap();
                if *cancel == Some(prompt) {
                    *cancel = None;
                    return Code::Canceled;
                }
                match prompt {
                    Prompt::Hello => Code::DeviceNotPresent,
                    Prompt::SignIn => Code::Verified,
                }
            })));
        prompts
    }

    pub(crate) fn cancel_next(&self, prompt: Prompt) {
        *self.cancel.lock().unwrap() = Some(prompt);
    }

    pub(crate) fn take(&self) -> Vec<Prompt> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

#[cfg(feature = "password-autosave")]
pub(crate) fn offered(profile: &PasswordProfile, view: WebViewHandle) -> bool {
    (profile.attached(view).unwrap().target.pending)().is_some()
}

#[test]
fn dropping_add_while_verification_is_pending_keeps_the_vault_empty() {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    let root = tempfile::tempdir().unwrap();
    let window = NonZeroIsize::new(1).unwrap();
    let profile = PasswordProfile::new(scope().store, root.path()).unwrap();
    let timeout = Duration::from_secs(10);
    let (prompt, started) = channel();
    let (approve, decision) = channel();
    let decision = Mutex::new(decision);
    profile
        .0
        .simulate_verification
        .replace(Some(Arc::new(move |kind| {
            assert_eq!(kind, Prompt::Hello);
            prompt.send(()).unwrap();
            decision.lock().unwrap().recv_timeout(timeout).unwrap()
        })));
    let accounts = wait(profile.accounts(window, ORIGIN)).unwrap();
    drop(profile);
    let mut add = Box::pin(accounts.add("cancelled", Zeroizing::new("synthetic".into())));
    assert!(add
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
        .is_pending());
    started.recv_timeout(timeout).unwrap();
    drop(add);
    approve.send(Code::DeviceNotPresent).unwrap();
    // The worker owns the last copy of the verifier until the write finishes.
    assert_eq!(
        started.recv_timeout(timeout),
        Err(RecvTimeoutError::Disconnected)
    );
    let reopened = PasswordProfile::new(scope().store, root.path()).unwrap();
    simulate_verification(&reopened);
    assert!(wait(reopened.accounts(window, ORIGIN))
        .unwrap()
        .labels()
        .is_empty());
}

#[test]
fn manual_changes_require_the_reviewed_store_origin_and_revision() {
    let root = tempfile::tempdir().unwrap();
    let window = NonZeroIsize::new(1).unwrap();
    let open = |store| {
        let profile = PasswordProfile::new(store, root.path()).unwrap();
        simulate_verification(&profile);
        profile
    };
    let profile = open(scope().store);
    let list = || wait(profile.accounts(window, ORIGIN)).unwrap();
    let other = open(scope().store);
    let password = || Zeroizing::new("synthetic".to_owned());
    for invalid in [
        "http://fixture.test",
        "https://fixture.test/path",
        "https://a@fixture.test",
    ] {
        assert!(wait(profile.accounts(window, invalid)).is_err());
    }
    let original = list();
    assert!(original.labels().is_empty() && original.origin() == ORIGIN);
    wait(list().add("one", password())).unwrap();
    let stale = list();
    wait(
        wait(other.accounts(window, ORIGIN))
            .unwrap()
            .add("two", password()),
    )
    .unwrap();
    assert_eq!(wait(stale.delete("one")), Err(Error::Stale));
    assert!(wait(other.accounts(window, "https://fixture.test:8443"))
        .unwrap()
        .labels()
        .is_empty());
    assert!(
        wait(open(WebsiteStoreId::try_from([8; 16]).unwrap()).accounts(window, ORIGIN))
            .unwrap()
            .labels()
            .is_empty()
    );
    assert_eq!(wait(list().add("one", password())), Err(Error::Conflict));
    assert_eq!(wait(list().edit("one", "two", None)), Err(Error::Conflict));
    assert_eq!(wait(list().delete("missing")), Err(Error::Stale));
    assert_eq!(wait(list().add("", password())), Err(Error::Conflict));
    assert_eq!(
        wait(list().edit("two", "two", Some(Zeroizing::new(String::new())))),
        Err(Error::Conflict)
    );
    assert!(wait(list().add("large", Zeroizing::new("x".repeat(4096)))).is_err());
    assert!(list().labels() == ["one", "two"]);
    wait(list().edit("one", "renamed", None)).unwrap();
    let records = other
        .access(scope(), window.get())
        .native()
        .authorized_read(ReadAuth::Verify, &|| Ok(()))
        .unwrap();
    assert!(records.accounts[0].label == "renamed" && records.accounts[0].password == password());
    drop(records);
    wait(list().delete("renamed")).unwrap();
    assert!(list().labels() == ["two"]);
    wait(list().delete("two")).unwrap();
    assert_eq!(wait(original.add("stale", password())), Err(Error::Stale));
    assert!(list().labels().is_empty());
    let accounts = list();
    fs::write(profile.0.storage.directory.join("owner"), b"changed").unwrap();
    assert_eq!(
        wait(accounts.add("stale", password())),
        Err(Error::Conflict)
    );
}

#[cfg(feature = "password-autosave")]
pub(crate) fn supply_custom(provider: &Custom, label: &str, secret: &str) {
    let records = PasswordRecords::from_accounts(
        Uuid::new_v4().into_bytes(),
        [
            ("other".to_owned(), Zeroizing::new("other".to_owned())),
            (label.to_owned(), Zeroizing::new(secret.to_owned())),
        ],
    )
    .unwrap();
    *provider.records.lock().unwrap() = Some(records);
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
