//! Sessions kept per profile in the vault, and the move from one keychain
//! item per session. Synthetic sessions only; nothing reads the keychain.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{KeyStore, MemoryKeys, Vault};
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_core::CliError;
use pk_cli_secrets::Secret;
use pk_med_smart::{
    account, decode_session, migrate_sessions, Migration, ProfileSessions, SessionStore,
    SmartSession,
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
    let removed = vault.remove_profile(two.profile().storage()).unwrap();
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

    vault.remove_profile(first.profile().storage()).unwrap();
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
