//! Sessions kept per profile in the vault, and the move from one keychain
//! item per session. Synthetic sessions only; nothing reads the keychain.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::refresh_lock::DELETED_UNSETTLED;
use pk_cli_auth::vault::{KeyStore, MemoryKeys, Refusal, Vault, KEY_UNUSABLE};
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_core::{CliError, Reason};
use pk_cli_secrets::Secret;
use pk_med_smart::{
    account, decode_session, migrate_sessions, remedy, Held, Migration, ProfileSessions,
    SessionStore, SmartSession,
};

const PATIENT: &str = "111111111";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pk-med-profiles-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn vault(&self, keys: &Arc<MemoryKeys>) -> Vault {
        Vault::new(Arc::clone(keys), self.0.join("vault"))
    }

    fn lock(&self) -> RefreshLock {
        RefreshLock::at(self.0.join("refresh.lock")).wait_at_most(Duration::from_secs(5))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn profile(name: &str) -> ProfileName {
    ProfileName::parse(name).unwrap()
}

/// `name`'s sessions, configured by a release from before storage names: the
/// entry records none, and the entries stay under the name.
fn sessions<'v>(vault: &'v Vault, name: &str) -> ProfileSessions<'v> {
    let configured: Profiles = serde_json::from_value(serde_json::json!({ name: {} })).unwrap();
    let stored = configured.stored(&profile(name)).unwrap();
    ProfileSessions::new(vault, stored, move || Ok(configured.clone()))
}

fn stored(organization: &str, patient: &str, token: &str) -> String {
    format!(
        r#"{{"format":1,"organization":"{organization}","patient":"{patient}","fhir_base":"https://fhir.example.test","token_endpoint":"https://fhir.example.test/token","client_id":"c","scope":"openid","tokens":{{"access_token":"{token}","token_type":"Bearer","obtained_at":0}}}}"#
    )
}

fn session(organization: &str, patient: &str, token: &str) -> SmartSession {
    decode_session(&stored(organization, patient, token)).unwrap()
}

#[test]
fn each_profile_keeps_its_own_sessions() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let vault = dir.vault(&keys);
    let one = sessions(&vault, "adult1");
    let two = sessions(&vault, "adult2");
    one.save(&session("org-1", PATIENT, "token-one")).unwrap();
    two.save(&session("org-1", PATIENT, "token-two")).unwrap();
    two.save(&session("org-2", "222222222", "token-three"))
        .unwrap();

    let acct = account("org-1", PATIENT);
    assert_eq!(
        one.load(&acct).unwrap().unwrap().tokens.access_token,
        "token-one"
    );
    assert_eq!(
        two.load(&acct).unwrap().unwrap().tokens.access_token,
        "token-two"
    );
    assert_eq!(one.accounts().unwrap(), std::slice::from_ref(&acct));
    assert_eq!(two.accounts().unwrap().len(), 2);
    assert_eq!(
        vault.names().unwrap(),
        [
            format!("adult1/org-1/{PATIENT}"),
            format!("adult2/org-1/{PATIENT}"),
            "adult2/org-2/222222222".to_string(),
        ]
    );

    vault
        .put("_client-secret", &Secret::new("synthetic-client-secret"))
        .unwrap();
    assert_eq!(
        two.accounts().unwrap().len(),
        2,
        "a CLI's own secret is no session"
    );
    let removed = vault.remove_owned(two.profile()).unwrap();
    assert_eq!(removed.removed, 2);
    assert!(vault.get("_client-secret").unwrap().is_some());
    assert!(two.load(&acct).unwrap().is_none());
    assert!(
        one.load(&acct).unwrap().is_some(),
        "another profile is untouched"
    );
}

/// A rename moves nothing, and neither a removed profile nor one added
/// again under its name gets what a command still running for it stores.
#[test]
fn a_session_stays_with_its_profile() {
    let dir = Dir::new();
    let vault = dir.vault(&Arc::new(MemoryKeys::new()));
    let config = Mutex::new(Profiles::new());
    let change = |f: &dyn Fn(&mut Profiles)| f(&mut config.lock().unwrap());
    let open = |name: &str| {
        let stored = config.lock().unwrap().stored(&profile(name)).unwrap();
        ProfileSessions::new(&vault, stored, || Ok(config.lock().unwrap().clone()))
    };
    let acct = account("org-1", PATIENT);

    change(&|p| assert!(p.add(profile("adult1"))));
    let first = open("adult1");
    first.save(&session("org-1", PATIENT, "first")).unwrap();
    let storage = first.profile().storage().as_str();
    assert_eq!(
        vault.names().unwrap(),
        [format!("{storage}/org-1/{PATIENT}")]
    );
    assert_ne!(storage, "adult1");

    change(&|p| p.rename(&profile("adult1"), &profile("adult3")).unwrap());
    let renamed = open("adult3");
    assert_eq!(renamed.accounts().unwrap(), std::slice::from_ref(&acct));
    first.save(&session("org-1", PATIENT, "renewed")).unwrap();
    let held = renamed.load(&acct).unwrap().unwrap();
    assert_eq!(held.tokens.access_token, "renewed");

    vault.remove_owned(first.profile()).unwrap();
    change(&|p| assert!(p.remove(&profile("adult3")) && p.add(profile("adult1"))));
    let old = MemoryKeys::new();
    old.set(&acct, &Secret::new(stored("org-1", PATIENT, "old")))
        .unwrap();
    for refused in [
        first.save(&session("org-1", PATIENT, "late")),
        first.may_save(),
        migrate_sessions(&old, &first, std::slice::from_ref(&acct), &dir.lock()).map(drop),
    ] {
        let e = refused.unwrap_err();
        assert!(e.to_string().contains("was removed while"), "{e}");
    }
    assert!(old.get(&acct).unwrap().is_some(), "nothing was moved");
    assert!(open("adult1").accounts().unwrap().is_empty());
    assert!(vault.names().unwrap().is_empty());
}

#[test]
fn many_sessions_cost_one_keychain_read() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    {
        let vault = dir.vault(&keys);
        for (name, patient) in [("adult1", "1"), ("adult1", "2"), ("adult2", "3")] {
            sessions(&vault, name)
                .save(&session("org-1", patient, "t"))
                .unwrap();
        }
    }
    let reads = keys.reads();
    let vault = dir.vault(&keys);
    for (name, patient) in [("adult1", "1"), ("adult1", "2"), ("adult2", "3")] {
        let sessions = sessions(&vault, name);
        assert!(sessions.load(&account("org-1", patient)).unwrap().is_some());
    }
    assert_eq!(keys.reads(), reads + 1, "one read for the process");
    assert_eq!(keys.writes(), 1, "one item ever written");
}

/// A run asks before each request whether its sign-in is still there.
#[test]
fn whether_a_session_is_stored_is_told_without_the_key() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let acct = account("org-1", PATIENT);
    sessions(&dir.vault(&keys), "adult1")
        .save(&session("org-1", PATIENT, "token"))
        .unwrap();
    // A vault that has not read its key yet.
    let (vault, reads) = (dir.vault(&keys), keys.reads());
    let one = sessions(&vault, "adult1");
    assert!(one.may_be_stored(&acct).unwrap());
    assert!(!one.may_be_stored(&account("org-2", PATIENT)).unwrap());
    assert!(!sessions(&vault, "adult2").may_be_stored(&acct).unwrap());
    one.delete(&acct).unwrap();
    assert!(!one.may_be_stored(&acct).unwrap());
    assert_eq!(keys.reads(), reads);
}

#[test]
fn an_account_of_another_shape_is_refused() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let vault = dir.vault(&keys);
    let sessions = sessions(&vault, "adult1");
    let err = sessions.load("org-1/111").unwrap_err();
    assert!(err.to_string().contains("pk_med_smart::account"), "{err}");
}

#[test]
fn old_items_move_into_a_profile_once() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let vault = dir.vault(&keys);
    let sessions = sessions(&vault, "adult1");
    let old = MemoryKeys::new();
    let moving = account("org-1", PATIENT);
    let kept = account("org-2", "222222222");
    let absent = account("org-3", "333333333");
    old.set(&moving, &Secret::new(stored("org-1", PATIENT, "old-token")))
        .unwrap();
    old.set(&kept, &Secret::new(stored("org-2", "222222222", "stale")))
        .unwrap();
    sessions
        .save(&session("org-2", "222222222", "newer"))
        .unwrap();

    let accounts = [moving.clone(), kept.clone(), absent];
    let done = migrate_sessions(&old, &sessions, &accounts, &dir.lock()).unwrap();
    assert_eq!(
        done,
        Migration {
            moved: 1,
            kept: 1,
            absent: 1
        }
    );
    let moved = sessions.load(&moving).unwrap().unwrap();
    assert_eq!(moved.tokens.access_token, "old-token");
    assert_eq!(
        sessions.load(&kept).unwrap().unwrap().tokens.access_token,
        "newer"
    );
    assert!(old.get(&moving).unwrap().is_none());
    assert!(old.get(&kept).unwrap().is_none());

    // Again: only lookups of items that are gone (no dialog), nothing written.
    let writes = keys.writes();
    let again = migrate_sessions(&old, &sessions, &accounts, &dir.lock()).unwrap();
    assert_eq!(
        again,
        Migration {
            moved: 0,
            kept: 2,
            absent: 1
        }
    );
    assert_eq!(keys.writes(), writes);
    assert_eq!(
        sessions.load(&moving).unwrap().unwrap().tokens.access_token,
        "old-token"
    );
}

fn obtained(organization: &str, patient: &str, token: &str, at: u64) -> String {
    stored(organization, patient, token)
        .replace(r#""obtained_at":0"#, &format!(r#""obtained_at":{at}"#))
}

#[test]
fn a_sign_in_after_a_downgrade_wins_over_the_older_copy() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let vault = dir.vault(&keys);
    let sessions = sessions(&vault, "adult1");
    let old = MemoryKeys::new();
    let newer = account("org-1", PATIENT);
    let older = account("org-2", "222222222");
    // Moved on the new release, then signed in again on the old one.
    vault
        .put(
            &sessions.entry_name(&newer).unwrap(),
            &Secret::new(obtained("org-1", PATIENT, "moved", 100)),
        )
        .unwrap();
    old.set(
        &newer,
        &Secret::new(obtained("org-1", PATIENT, "signed-in-again", 200)),
    )
    .unwrap();
    // An old item older than the profile's copy loses.
    vault
        .put(
            &sessions.entry_name(&older).unwrap(),
            &Secret::new(obtained("org-2", "222222222", "current", 300)),
        )
        .unwrap();
    old.set(
        &older,
        &Secret::new(obtained("org-2", "222222222", "stale", 200)),
    )
    .unwrap();

    let done = migrate_sessions(
        &old,
        &sessions,
        &[newer.clone(), older.clone()],
        &dir.lock(),
    )
    .unwrap();
    assert_eq!((done.moved, done.kept, done.absent), (1, 1, 0));
    assert_eq!(
        sessions.load(&newer).unwrap().unwrap().tokens.access_token,
        "signed-in-again"
    );
    assert_eq!(
        sessions.load(&older).unwrap().unwrap().tokens.access_token,
        "current"
    );
    assert!(old.get(&newer).unwrap().is_none());
    assert!(old.get(&older).unwrap().is_none());
}

#[test]
fn when_both_copies_exist_the_readable_and_newer_one_wins() {
    // (profile's copy, old item, the token kept)
    let cases = [
        (
            obtained("org-1", PATIENT, "profile", 100),
            "not a session".to_string(),
            "profile",
        ),
        (
            "not a session".to_string(),
            obtained("org-1", PATIENT, "old", 100),
            "old",
        ),
        (
            obtained("org-1", PATIENT, "profile", 100),
            obtained("org-1", PATIENT, "old", 100),
            "profile",
        ),
    ];
    for (held, item, kept) in cases {
        let dir = Dir::new();
        let keys = Arc::new(MemoryKeys::new());
        let vault = dir.vault(&keys);
        let sessions = sessions(&vault, "adult1");
        let acct = account("org-1", PATIENT);
        vault
            .put(&sessions.entry_name(&acct).unwrap(), &Secret::new(held))
            .unwrap();
        let old = MemoryKeys::new();
        old.set(&acct, &Secret::new(item)).unwrap();
        migrate_sessions(&old, &sessions, std::slice::from_ref(&acct), &dir.lock()).unwrap();
        assert_eq!(
            sessions.load(&acct).unwrap().unwrap().tokens.access_token,
            kept
        );
        assert!(
            old.get(&acct).unwrap().is_none(),
            "the old item is gone either way"
        );
    }
}

/// A keychain whose errors quote the account, as the real one's can.
struct Quoting;

impl KeyStore for Quoting {
    fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
        Err(CliError::Keychain(format!("item `{account}` is damaged")))
    }

    fn set(&self, _: &str, _: &Secret) -> Result<(), CliError> {
        unreachable!()
    }

    fn delete(&self, _: &str) -> Result<bool, CliError> {
        unreachable!()
    }
}

#[test]
fn a_failed_move_names_no_patient() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let vault = dir.vault(&keys);
    let sessions = sessions(&vault, "adult1");
    let err = migrate_sessions(
        &Quoting,
        &sessions,
        &[account("org-1", PATIENT)],
        &dir.lock(),
    )
    .unwrap_err();
    let text = err.to_string();
    assert!(!text.contains(PATIENT), "{text}");
    assert!(text.contains("smart/org-1/…"), "{text}");
}

fn with_refresh(token: &str, refresh: &str) -> SmartSession {
    let mut s = session("org-1", PATIENT, token);
    s.tokens.refresh_token = Some(refresh.into());
    s
}

/// Every way the keychain does not give the key, with the exit code of each.
const NOT_GIVEN: [(Option<Refusal>, i32); 4] = [
    (Some(Refusal::Denied), 1),
    (Some(Refusal::Refused), 3),
    (Some(Refusal::Unanswered), 3),
    (None, 5),
];

fn stop(keys: &MemoryKeys, how: Option<Refusal>) {
    match how {
        Some(how) => keys.refuse(how),
        None => keys.cut_off(),
    }
}

/// Only what can never be read is lost. A key that was not given, or a session
/// that a newer release wrote, is an error.
#[test]
fn a_lost_session_is_told_from_one_that_was_not_given() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let acct = account("org-1", PATIENT);
    {
        let vault = dir.vault(&keys);
        let sessions = sessions(&vault, "adult1");
        assert!(matches!(sessions.held(&acct).unwrap(), Held::Nothing));
        sessions.before_signin().unwrap();
        sessions.save(&session("org-1", PATIENT, "t")).unwrap();
        assert!(matches!(sessions.held(&acct).unwrap(), Held::Is(_)));
    }
    for (how, exit) in NOT_GIVEN {
        stop(&keys, how);
        let vault = dir.vault(&keys);
        let sessions = sessions(&vault, "adult1");
        for e in [
            sessions.held(&acct).unwrap_err(),
            sessions.load(&acct).unwrap_err(),
            sessions.before_signin().unwrap_err(),
        ] {
            assert!(e.key_not_given(), "{how:?}: {e}");
            assert_eq!(e.exit_code(), exit, "{how:?}: {e}");
        }
        keys.reconnect();
    }

    let vault = dir.vault(&keys);
    let here = sessions(&vault, "adult1");
    let name = here.entry_name(&acct).unwrap();
    vault.put(&name, &Secret::new("not a session")).unwrap();
    let Held::Lost(e) = here.held(&acct).unwrap() else {
        panic!("a session that does not read is lost");
    };
    assert_eq!(e.reason(), Some(Reason::CredentialUnreadable));
    assert_eq!(e.remedy(), Some(remedy::CLEAR_AND_SIGN_IN_AGAIN));
    let newer = stored("org-1", PATIENT, "t").replace(r#""format":1"#, r#""format":2"#);
    vault.put(&name, &Secret::new(newer)).unwrap();
    let e = here.held(&acct).unwrap_err();
    assert_eq!((e.reason(), e.remedy()), (None, Some(remedy::UPDATE)));

    keys.forget();
    let vault = dir.vault(&keys);
    let here = sessions(&vault, "adult1");
    let Held::Lost(e) = here.held(&acct).unwrap() else {
        panic!("a lost key loses the session");
    };
    assert_eq!(e.reason(), Some(KEY_UNUSABLE));
    assert_eq!(
        here.before_signin().unwrap_err().reason(),
        Some(KEY_UNUSABLE)
    );
}

/// What a sign-out did to the server, in order.
#[derive(Default)]
struct Ended(Mutex<Vec<String>>);

impl Ended {
    fn end(&self, s: &SmartSession) -> bool {
        self.0.lock().unwrap().push(s.tokens.access_token.clone());
        true
    }
    fn seen(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// A sign-in is ended while it is still stored. What is stored meanwhile is
/// deleted and ended too, a renewal of the same sign-in deleted alone, and
/// another profile's is left.
#[test]
fn a_sign_out_ends_each_sign_in_once() {
    let cases = [
        (None, vec!["first"]),
        (
            Some(with_refresh("second", "refresh-2")),
            vec!["first", "second"],
        ),
        (Some(with_refresh("renewed", "refresh-1")), vec!["first"]),
    ];
    for removal in [false, true] {
        for (meanwhile, expected) in &cases {
            let dir = Dir::new();
            let vault = dir.vault(&Arc::new(MemoryKeys::new()));
            let (one, two) = (sessions(&vault, "adult1"), sessions(&vault, "adult2"));
            let acct = account("org-1", PATIENT);
            one.save(&with_refresh("first", "refresh-1")).unwrap();
            two.save(&with_refresh("other", "refresh-3")).unwrap();
            let ended = Ended::default();
            let end = |s: &SmartSession| {
                if ended.seen().is_empty() {
                    let stored = one.load(&acct).unwrap().unwrap();
                    assert_eq!(stored.tokens.access_token, s.tokens.access_token);
                    if let Some(other) = meanwhile {
                        one.save(other).unwrap();
                    }
                }
                ended.end(s)
            };
            let (rows, dropped) = (Mutex::new(0), Mutex::new(false));
            let also = || {
                *rows.lock().unwrap() += 1;
                Ok(())
            };
            let lock = dir.lock();
            let done = if removal {
                let drop_entry = || {
                    *dropped.lock().unwrap() = true;
                    Ok(())
                };
                let forget = || Ok(true);
                let done = one
                    .remove(&lock, &end, &also, Some(&forget), &drop_entry)
                    .unwrap();
                assert_eq!(done.unreadable, 0);
                assert_eq!(done.signed_out.browser_profile_removed, Some(true));
                done.signed_out
            } else {
                one.sign_out(&lock, &acct, &end, &also).unwrap()
            };
            assert!(done.removed && done.ended == Some(true) && done.lost.is_empty());
            assert_eq!(&ended.seen(), expected, "removal: {removal}");
            assert_eq!(
                (*rows.lock().unwrap(), *dropped.lock().unwrap()),
                (1, removal)
            );
            assert!(one.load(&acct).unwrap().is_none());
            assert!(two.load(&acct).unwrap().is_some(), "another profile's");
        }
    }
}

/// A key that is not given stops a sign-out and a removal before anything is
/// ended or deleted, and so does a session a newer release wrote.
#[test]
fn a_sign_out_that_cannot_read_changes_nothing() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let acct = account("org-1", PATIENT);
    sessions(&dir.vault(&keys), "adult1")
        .save(&with_refresh("first", "refresh-1"))
        .unwrap();
    let never = |_: &SmartSession| -> bool { panic!("a sign-in was ended") };
    let also = || -> Result<(), CliError> { panic!("something was deleted") };
    let forget = || -> Result<bool, CliError> { panic!("the browser profile was removed") };
    let drop_entry = || -> Result<(), CliError> { panic!("the config entry was dropped") };
    let refused = |exit: i32| {
        let vault = dir.vault(&keys);
        let one = sessions(&vault, "adult1");
        let lock = dir.lock();
        for e in [
            one.sign_out(&lock, &acct, &never, &also).unwrap_err(),
            one.remove(&lock, &never, &also, Some(&forget), &drop_entry)
                .unwrap_err(),
        ] {
            assert_eq!(e.exit_code(), exit, "{e}");
        }
        assert!(vault.contains(&one.entry_name(&acct).unwrap()).unwrap());
    };
    for (how, exit) in NOT_GIVEN {
        stop(&keys, how);
        refused(exit);
        keys.reconnect();
    }
    {
        let vault = dir.vault(&keys);
        let name = sessions(&vault, "adult1").entry_name(&acct).unwrap();
        let newer = stored("org-1", PATIENT, "t").replace(r#""format":1"#, r#""format":2"#);
        vault.put(&name, &Secret::new(newer)).unwrap();
    }
    refused(1);
}

/// A lost session is deleted unrevoked and said to be. With the vault's key
/// lost a removal cannot tell whose an entry is, and changes nothing.
#[test]
fn a_lost_session_is_deleted_unrevoked() {
    let dir = Dir::new();
    let keys = Arc::new(MemoryKeys::new());
    let acct = account("org-1", PATIENT);
    let never = |_: &SmartSession| -> bool { panic!("a sign-in was ended") };
    let (nothing, drop_entry) = (|| Ok(()), || Ok(()));
    for removal in [false, true] {
        let vault = dir.vault(&keys);
        let one = sessions(&vault, "adult1");
        let name = one.entry_name(&acct).unwrap();
        vault.put(&name, &Secret::new("not a session")).unwrap();
        let lock = dir.lock();
        let done = if removal {
            one.remove(&lock, &never, &nothing, None, &drop_entry)
                .unwrap()
                .signed_out
        } else {
            one.sign_out(&lock, &acct, &never, &nothing).unwrap()
        };
        assert_eq!((done.removed, done.ended, done.lost.len()), (true, None, 1));
        assert!(!vault.contains(&name).unwrap());
    }

    sessions(&dir.vault(&keys), "adult1")
        .save(&session("org-1", PATIENT, "t"))
        .unwrap();
    keys.forget();
    let vault = dir.vault(&keys);
    let one = sessions(&vault, "adult1");
    let e = one
        .remove(&dir.lock(), &never, &nothing, None, &drop_entry)
        .unwrap_err();
    assert_eq!(e.reason(), Some(KEY_UNUSABLE));
    assert!(vault.contains(&one.entry_name(&acct).unwrap()).unwrap());
    let done = one.sign_out(&dir.lock(), &acct, &never, &nothing).unwrap();
    assert_eq!((done.removed, done.lost.len()), (true, 1));
}

/// With the lock held by another process past the wait, what was deleted is
/// ended before the error that says to run it again, and the profile stays.
#[test]
fn a_removal_without_the_lock_ends_what_it_deleted() {
    let dir = Dir::new();
    let vault = dir.vault(&Arc::new(MemoryKeys::new()));
    let one = sessions(&vault, "adult1");
    one.save(&with_refresh("first", "refresh-1")).unwrap();
    let ended = Ended::default();
    let end = |s: &SmartSession| {
        if ended.seen().is_empty() {
            one.save(&with_refresh("second", "refresh-2")).unwrap();
        }
        ended.end(s)
    };
    let drop_entry = || -> Result<(), CliError> { panic!("the config entry was dropped") };
    let brief = dir.lock().wait_at_most(Duration::from_millis(50));
    let e = dir
        .lock()
        .hold(|| Ok(one.remove(&brief, &end, &|| Ok(()), None, &drop_entry)))
        .unwrap()
        .unwrap_err();
    assert_eq!((e.exit_code(), e.reason()), (5, Some(DELETED_UNSETTLED)));
    assert_eq!(ended.seen(), ["first", "second"]);
    assert!(one.accounts().unwrap().is_empty());
}

/// A move stops at a session a newer release wrote, on either side, and at a
/// keychain that does not give an item or the vault's key.
#[test]
fn a_move_leaves_what_it_cannot_judge() {
    let newer = stored("org-1", PATIENT, "newer").replace(r#""format":1"#, r#""format":2"#);
    let current = stored("org-1", PATIENT, "current");
    for (held, item) in [
        (Some(&newer), &current),
        (Some(&current), &newer),
        (None, &newer),
    ] {
        let dir = Dir::new();
        let vault = dir.vault(&Arc::new(MemoryKeys::new()));
        let sessions = sessions(&vault, "adult1");
        let acct = account("org-1", PATIENT);
        let name = sessions.entry_name(&acct).unwrap();
        if let Some(held) = held {
            vault.put(&name, &Secret::new(held)).unwrap();
        }
        let old = MemoryKeys::new();
        old.set(&acct, &Secret::new(item)).unwrap();
        let e = migrate_sessions(&old, &sessions, std::slice::from_ref(&acct), &dir.lock())
            .unwrap_err();
        assert_eq!(e.remedy(), Some(remedy::UPDATE));
        let kept = vault.get(&name).unwrap();
        assert_eq!(kept.as_ref().map(|s| s.expose()), held.map(String::as_str));
        assert_eq!(old.get(&acct).unwrap().unwrap().expose(), item);
    }

    for (how, exit) in NOT_GIVEN {
        for of_the_vault in [true, false] {
            let dir = Dir::new();
            let (keys, old) = (Arc::new(MemoryKeys::new()), MemoryKeys::new());
            let acct = account("org-1", PATIENT);
            old.set(&acct, &Secret::new(&current)).unwrap();
            sessions(&dir.vault(&keys), "adult1")
                .save(&session("org-1", PATIENT, "held"))
                .unwrap();
            stop(if of_the_vault { &keys } else { &old }, how);
            let vault = dir.vault(&keys);
            let here = sessions(&vault, "adult1");
            let e = migrate_sessions(&old, &here, std::slice::from_ref(&acct), &dir.lock())
                .unwrap_err();
            assert!(e.key_not_given(), "{e}");
            assert_eq!(e.exit_code(), exit, "{e}");
            keys.reconnect();
            old.reconnect();
            let held = here.load(&acct).unwrap().unwrap();
            assert_eq!(held.tokens.access_token, "held");
            assert!(old.get(&acct).unwrap().is_some());
        }
    }
}

/// With the vault's key lost no session can be written, so a move stops before
/// it touches the old item, whether that reads, does not, or is not there.
#[test]
fn a_move_with_the_key_lost_changes_nothing() {
    for item in [
        Some(stored("org-1", PATIENT, "old")),
        Some("not a session".into()),
        None,
    ] {
        let dir = Dir::new();
        let (keys, old) = (Arc::new(MemoryKeys::new()), MemoryKeys::new());
        let acct = account("org-1", PATIENT);
        if let Some(item) = &item {
            old.set(&acct, &Secret::new(item)).unwrap();
        }
        sessions(&dir.vault(&keys), "adult1")
            .save(&session("org-1", PATIENT, "held"))
            .unwrap();
        keys.forget();
        let vault = dir.vault(&keys);
        let here = sessions(&vault, "adult1");
        let e =
            migrate_sessions(&old, &here, std::slice::from_ref(&acct), &dir.lock()).unwrap_err();
        assert_eq!(e.reason(), Some(KEY_UNUSABLE), "{item:?}");
        assert_eq!(old.get(&acct).unwrap().is_some(), item.is_some());
        assert!(vault.contains(&here.entry_name(&acct).unwrap()).unwrap());
    }
}

/// A file that does not decrypt names no profile: a removal leaves it and
/// counts it, since it may have been a sign-in of the removed one.
#[test]
fn a_removal_counts_the_files_it_cannot_read() {
    let dir = Dir::new();
    let vault = dir.vault(&Arc::new(MemoryKeys::new()));
    let one = sessions(&vault, "adult1");
    one.save(&with_refresh("first", "refresh-1")).unwrap();
    let damaged = dir.0.join("vault").join(format!("{}.pkv", "ab".repeat(32)));
    std::fs::write(&damaged, b"damaged").unwrap();
    let (end, nothing) = (|_: &SmartSession| true, || Ok(()));
    let done = one
        .remove(&dir.lock(), &end, &nothing, None, &nothing)
        .unwrap();
    assert_eq!((done.signed_out.removed, done.unreadable), (true, 1));
    assert!(damaged.exists());
}

/// No window opens for a profile that was removed, also when one of its name
/// was added since: its sign-in could not be stored.
#[test]
fn a_removed_profile_signs_nobody_in() {
    let dir = Dir::new();
    let vault = dir.vault(&Arc::new(MemoryKeys::new()));
    let gone = sessions(&vault, "adult1").profile().clone();
    for added_again in [false, true] {
        let mut now = Profiles::new();
        assert!(!added_again || now.add(profile("adult1")));
        let one = ProfileSessions::new(&vault, gone.clone(), move || Ok(now.clone()));
        let e = one.before_signin().unwrap_err();
        assert!(e.to_string().contains("was removed while"), "{e}");
    }
}
