//! What a CLI keeps under a profile's name, and the changes to it
//! (`pk_med_records::logins`). Dummy sign-ins in a temp dir, with the vault's
//! key in memory; no test starts Chrome.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_core::{lock_file, CliError};
use pk_med_records::logins::{BrowserProfiles, Claim, Logins, SignInIndex};
use pk_med_records::test_util::logins::TempLogins;
use pk_med_records::{require_source, Configured, EarlierSignIns, ProfileState, SourceFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Default, Serialize, Deserialize)]
struct Config {
    #[serde(default)]
    profiles: Profiles,
    #[serde(default, skip_serializing_if = "ProfileState::is_empty")]
    profile_state: ProfileState,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// A CLI's config from before the state.
#[derive(Default, Serialize, Deserialize)]
struct OldConfig {
    #[serde(default)]
    profiles: Profiles,
}

/// What each step of a rename does in a test, the Chrome profiles and index
/// rows under their names.
#[derive(Default)]
struct Kept {
    names: Mutex<BTreeSet<String>>,
    /// Run by the next move, then gone: a refusal, or a fault in what
    /// follows.
    #[allow(clippy::type_complexity)]
    next: Mutex<Option<Box<dyn FnOnce() -> Result<(), CliError> + Send>>>,
}

impl Kept {
    fn of(names: &[&str]) -> Self {
        let kept = Self::default();
        kept.names
            .lock()
            .unwrap()
            .extend(names.iter().map(|n| n.to_string()));
        kept
    }

    fn next(&self, then: impl FnOnce() -> Result<(), CliError> + Send + 'static) {
        *self.next.lock().unwrap() = Some(Box::new(then));
    }

    fn all(&self) -> Vec<String> {
        self.names.lock().unwrap().iter().cloned().collect()
    }

    fn holds(&self, name: &ProfileName) -> Result<bool, CliError> {
        Ok(self.names.lock().unwrap().contains(name.as_str()))
    }

    fn mv(&self, from: &ProfileName, to: &ProfileName) -> Result<bool, CliError> {
        if let Some(then) = self.next.lock().unwrap().take() {
            then()?;
        }
        let mut names = self.names.lock().unwrap();
        let moved = names.remove(from.as_str());
        if moved {
            names.insert(to.to_string());
        }
        Ok(moved)
    }
}

struct Browser<'a>(&'a Kept);
impl BrowserProfiles for Browser<'_> {
    fn exists(&self, name: &ProfileName) -> Result<bool, CliError> {
        self.0.holds(name)
    }
    fn rename(&self, from: &ProfileName, to: &ProfileName) -> Result<bool, CliError> {
        self.0.mv(from, to)
    }
}

impl SignInIndex for Kept {
    fn has(&self, name: &ProfileName) -> Result<bool, CliError> {
        self.holds(name)
    }
    fn rename(&self, from: &ProfileName, to: &ProfileName) -> Result<(), CliError> {
        self.mv(from, to).map(drop)
    }
}

fn put(at: &TempLogins, entry: &str, value: &str) {
    at.vault
        .put(entry, &pk_cli_secrets::Secret::new(value))
        .unwrap();
}

fn held(at: &TempLogins, entry: &str) -> Option<String> {
    at.vault.get(entry).unwrap().map(|s| s.expose().to_string())
}

fn config(at: &TempLogins) -> Value {
    Value::Object(at.config.load::<Map<String, Value>>().unwrap())
}

fn rename(logins: &Logins, from: &str, to: &str) -> Result<(), CliError> {
    let name = |n: &str| ProfileName::parse(n).unwrap();
    logins.rename(&name(from), &name(to)).map(drop)
}

/// Exit 2 naming the rename that has to be finished.
#[track_caller]
fn names_the_rename<T>(refused: Result<T, CliError>) {
    let e = refused.err().expect("refused");
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(
        e.to_string()
            .contains("`uhc profiles rename adult1 adult3`"),
        "{e}"
    );
}

#[test]
fn a_rename_moves_everything_and_keeps_the_rest_of_the_config() {
    let at = TempLogins::new("uhc", &["adult1", "adult2"]);
    at.config
        .save(&json!({
            "before": 1,
            "profiles": { "adult1": { "grants": ["a"] }, "adult2": {} },
            "after": { "kept": true },
        }))
        .unwrap();
    put(&at, "adult1/org/a", "one");
    put(&at, "adult1/org/b", "two");
    put(&at, "adult2/org/a", "other");
    let (browser, index) = (Kept::of(&["adult1"]), Kept::of(&["adult1", "adult2"]));
    let logins = at
        .logins::<Config>()
        .with_browser(Browser(&browser))
        .with_index(&index);
    rename(&logins, "adult1", "adult3").unwrap();
    assert_eq!(
        at.vault.names().unwrap(),
        ["adult2/org/a", "adult3/org/a", "adult3/org/b"]
    );
    assert_eq!(held(&at, "adult3/org/b").as_deref(), Some("two"));
    assert_eq!(browser.all(), ["adult3"]);
    assert_eq!(index.all(), ["adult2", "adult3"]);
    let now = config(&at);
    assert_eq!(
        now["profiles"],
        json!({ "adult2": {}, "adult3": { "grants": ["a"] } })
    );
    assert_eq!(now["profile_state"].get("renaming"), None);
    assert_eq!(
        (&now["before"], &now["after"]["kept"]),
        (&json!(1), &json!(true))
    );
}

/// Each thing that can refuse a rename does so with nothing moved and
/// nothing marked.
#[test]
fn a_rename_is_refused_before_anything_moves() {
    let refused = |keep: &str, from: &str, to: &str| {
        let at = TempLogins::new("uhc", &["adult1", "adult2"]);
        let (browser, index) = (Kept::of(&["adult1"]), Kept::of(&["adult1"]));
        put(&at, "adult1/session", "one");
        match keep {
            "vault" => put(&at, "adult3/session", "someone's"),
            "browser" => browser.names.lock().unwrap().extend(["adult3".to_string()]),
            "index" => index.names.lock().unwrap().extend(["adult3".to_string()]),
            _ => {}
        }
        let before = (
            config(&at),
            at.vault.names().unwrap(),
            browser.all(),
            index.all(),
        );
        let logins = at
            .logins::<Config>()
            .with_browser(Browser(&browser))
            .with_index(&index);
        let e = rename(&logins, from, to).unwrap_err();
        assert_eq!(e.exit_code(), 2, "{keep}: {e}");
        let after = (
            config(&at),
            at.vault.names().unwrap(),
            browser.all(),
            index.all(),
        );
        assert_eq!(before, after, "{keep}");
        e.to_string()
    };
    refused("", "adult1", "adult2");
    refused("", "adult1", "adult1");
    refused("", "adult4", "adult3");
    for keep in ["vault", "browser", "index"] {
        let text = refused(keep, "adult1", "adult3");
        assert!(text.contains("uhc profiles add adult3"), "{text}");
        assert!(text.contains("uhc profiles remove adult3"), "{text}");
        // The same when the profile has no sign-in to move: it would take
        // over the one under the new name.
        refused(keep, "adult2", "adult3");
    }
}

/// The way out that refusal names.
#[test]
fn a_sign_in_under_an_unlisted_name_is_cleared_by_adding_and_removing_it() {
    let at = TempLogins::new("uhc", &["adult1"]);
    put(&at, "adult3/session", "someone's");
    let logins = at.logins::<Config>();
    assert!(rename(&logins, "adult1", "adult3").is_err());
    let adult3 = at.name("adult3");
    logins.add(&adult3).unwrap();
    logins
        .remove(&adult3, |claim| forget(&at, &logins, claim))
        .unwrap();
    rename(&logins, "adult1", "adult3").unwrap();
    assert!(at.vault.names().unwrap().is_empty());
}

/// Stopped after each step, a rename leaves its mark, refuses every change
/// to either name, and finishes when run again.
#[test]
fn a_stopped_rename_is_finished_before_either_name_changes() {
    for stop in ["vault", "index", "config"] {
        let at = TempLogins::new("uhc", &["adult1", "adult2"]);
        put(&at, "adult1/session", "one");
        let (browser, index) = (Kept::of(&["adult1"]), Kept::of(&["adult1"]));
        let logins = at
            .logins::<Config>()
            .with_browser(Browser(&browser))
            .with_index(&index);
        let running = logins.claim(&at.name("adult1")).unwrap();
        let keys = at.keys.clone();
        let holder = std::sync::Arc::new(Mutex::new(None));
        match stop {
            "vault" => browser.next(move || {
                keys.cut_off();
                Ok(())
            }),
            "index" => index.next(|| Err(CliError::Other("no space".into()))),
            _ => {
                let (path, holder) = (at.config.lock_path().unwrap(), holder.clone());
                index.next(move || {
                    let wait = Duration::ZERO;
                    let lock = lock_file::acquire(&path, wait, wait, || {});
                    *holder.lock().unwrap() = Some(lock.ok().unwrap());
                    Ok(())
                });
            }
        }
        let e = rename(&logins, "adult1", "adult3").unwrap_err();
        assert!(
            e.to_string().contains("uhc profiles rename adult1 adult3"),
            "{stop}: {e}"
        );
        at.keys.reconnect();
        holder.lock().unwrap().take();
        assert_eq!(
            config(&at)["profile_state"]["renaming"],
            json!({ "adult1": "adult3" })
        );

        // What ran before it, and everything after it.
        let write = || -> Result<(), CliError> { panic!("{stop}: changed a sign-in") };
        names_the_rename(logins.store(&running, write));
        names_the_rename(logins.write_back(&running, write));
        names_the_rename(logins.forget(&running, write));
        names_the_rename(logins.before_sign_in(&at.name("adult1")));
        names_the_rename(logins.claim(&at.name("adult3")));
        names_the_rename(logins.add(&at.name("adult3")));
        names_the_rename(logins.remove(&at.name("adult1"), |_| write()));
        names_the_rename(rename(&logins, "adult1", "adult4"));
        names_the_rename(rename(&logins, "adult3", "adult1"));
        names_the_rename(rename(&logins, "adult2", "adult3"));
        let configured = Configured::load("uhc", &at.config, EarlierSignIns::Never).unwrap();
        let flags =
            SourceFlags::<pk_med_records::profile::NoHelp>::new(Some("adult3".into()), None);
        names_the_rename(require_source(&flags, &configured));
        // Another profile is not held up.
        let other = logins.claim(&at.name("adult2")).unwrap();
        logins.store(&other, || Ok(())).unwrap();

        rename(&logins, "adult1", "adult3").unwrap();
        assert_eq!(at.vault.names().unwrap(), ["adult3/session"], "{stop}");
        assert_eq!(held(&at, "adult3/session").as_deref(), Some("one"));
        assert_eq!(
            (browser.all(), index.all()),
            (vec!["adult3".into()], vec!["adult3".into()])
        );
        assert_eq!(
            config(&at)["profiles"],
            json!({ "adult2": {}, "adult3": {} })
        );
        logins.claim(&at.name("adult3")).unwrap();
    }
}

/// A Chrome that has the profile open refuses the first move, so nothing is
/// left to finish.
#[test]
fn a_refused_first_move_leaves_no_mark() {
    let at = TempLogins::new("uhc", &["adult1"]);
    put(&at, "adult1/session", "one");
    let browser = Kept::of(&["adult1"]);
    let logins = at.logins::<Config>().with_browser(Browser(&browser));
    browser.next(|| Err(CliError::Usage("close that window".into())));
    assert_eq!(
        rename(&logins, "adult1", "adult3").unwrap_err().exit_code(),
        2
    );
    assert_eq!(config(&at).get("profile_state"), None);
    logins.claim(&at.name("adult1")).unwrap();
    rename(&logins, "adult1", "adult3").unwrap();
}

/// The keychain is asked before anything is marked.
#[test]
fn a_keychain_out_of_reach_begins_no_rename() {
    let at = TempLogins::new("uhc", &["adult1"]);
    put(&at, "adult1/session", "one");
    at.keys.cut_off();
    let vault = pk_cli_auth::vault::Vault::new(at.keys.clone(), at.vault.dir());
    let logins = Logins::new::<Config>("uhc", &at.config, Some(&vault)).unwrap();
    assert!(rename(&logins, "adult1", "adult3").is_err());
    assert_eq!(config(&at).get("profile_state"), None);
}

/// An older release does not obey the mark. What it wrote under the old name
/// since is the newer sign-in.
#[test]
fn a_resumed_rename_keeps_what_the_old_name_has_now() {
    let at = TempLogins::new("uhc", &["adult1"]);
    at.config
        .save(&json!({
            "profiles": { "adult1": { "label": "new" } },
            "profile_state": { "renaming": { "adult1": "adult3" } },
        }))
        .unwrap();
    put(&at, "adult1/session", "renewed since");
    put(&at, "adult3/session", "the copy");
    rename(&at.logins::<Config>(), "adult1", "adult3").unwrap();
    assert_eq!(at.vault.names().unwrap(), ["adult3/session"]);
    assert_eq!(
        held(&at, "adult3/session").as_deref(),
        Some("renewed since")
    );
    assert_eq!(
        config(&at)["profiles"],
        json!({ "adult3": { "label": "new" } })
    );
}

/// The check `auth login` makes when it stores, on the config as it is then.
#[test]
fn a_sign_in_stores_nothing_once_its_profile_has_changed() {
    type Change = fn(&TempLogins, &Logins);
    let changes: &[(&str, Change)] = &[
        ("renamed", |_, l| rename(l, "adult1", "adult3").unwrap()),
        ("removed", |at, l| {
            l.remove(&at.name("adult1"), |c| forget(at, l, c)).unwrap()
        }),
        ("removed and added", |at, l| {
            l.remove(&at.name("adult1"), |c| forget(at, l, c)).unwrap();
            assert!(l.add(&at.name("adult1")).unwrap());
        }),
        ("renamed, and the name given to another", |_, l| {
            rename(l, "adult1", "adult3").unwrap();
            rename(l, "adult2", "adult1").unwrap();
        }),
    ];
    for (what, change) in changes {
        let at = TempLogins::new("uhc", &["adult1", "adult2"]);
        let logins = at.logins::<Config>();
        let claim = logins.before_sign_in(&at.name("adult1")).unwrap();
        change(&at, &logins);
        let e = logins
            .store(&claim, || {
                put(&at, "adult1/session", "someone's");
                Ok(())
            })
            .unwrap_err();
        assert_eq!(e.exit_code(), 1, "{what}: {e}");
        assert!(e.to_string().contains("renamed or removed"), "{what}: {e}");
        assert!(at.vault.names().unwrap().is_empty(), "{what}");
    }
    // With the profile as it was, it is stored.
    let at = TempLogins::new("uhc", &["adult1", "adult2"]);
    let logins = at.logins::<Config>();
    let claim = logins.before_sign_in(&at.name("adult1")).unwrap();
    rename(&logins, "adult2", "adult3").unwrap();
    logins
        .store(&claim, || {
            put(&at, "adult1/session", "one");
            Ok(())
        })
        .unwrap();
    assert_eq!(held(&at, "adult1/session").as_deref(), Some("one"));
}

/// A logout that waits for the lock while a rename finishes says the sign-in
/// is still there, under its new name.
#[test]
fn a_logout_that_waited_for_a_rename_reports_it() {
    let at = TempLogins::new("uhc", &["adult1"]);
    put(&at, "adult1/session", "one");
    let logins = at.logins::<Config>();
    let claim = logins.claim(&at.name("adult1")).unwrap();
    std::thread::scope(|s| {
        let (begun, begins) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (at, lock) = (&at, logins.lock().clone());
        s.spawn(move || {
            lock.hold(|| {
                begun.send(()).unwrap();
                wait.recv().unwrap();
                // The rename, as another process holding the lock makes it.
                at.vault.rename_profile("adult1", "adult3").unwrap();
                at.config
                    .save(&json!({ "profiles": { "adult3": {} } }))
                    .unwrap();
                Ok(())
            })
            .unwrap();
        });
        begins.recv().unwrap();
        let first = Mutex::new(Some(go));
        let e = logins
            .forget(&claim, || {
                // Found before the rename wrote; then the rename runs.
                if let Some(go) = first.lock().unwrap().take() {
                    go.send(()).unwrap();
                }
                Ok(())
            })
            .unwrap_err();
        assert!(e.to_string().contains("renamed or removed"), "{e}");
    });
    assert_eq!(held(&at, "adult3/session").as_deref(), Some("one"));
}

fn forget(at: &TempLogins, logins: &Logins, claim: &Claim) -> Result<(), CliError> {
    logins.forget(claim, || {
        at.vault.remove_profile(claim.profile().as_str()).map(drop)
    })
}

#[test]
fn a_removal_holds_off_a_sign_in_and_a_failed_one_keeps_the_profile() {
    let at = TempLogins::new("uhc", &["adult1", "adult2"]);
    put(&at, "adult1/session", "one");
    let logins = at.logins::<Config>();
    let adult1 = at.name("adult1");
    let failed = logins.remove(&adult1, |_| -> Result<(), _> {
        let e = logins.claim(&adult1).unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert!(e.to_string().contains("uhc profiles remove adult1"), "{e}");
        Err(CliError::Other("no space".into()))
    });
    assert!(failed.unwrap_err().to_string().contains("no space"));
    logins.claim(&adult1).unwrap();

    logins
        .remove(&adult1, |claim| forget(&at, &logins, claim))
        .unwrap();
    assert!(at.vault.names().unwrap().is_empty());
    assert_eq!(config(&at)["profiles"], json!({ "adult2": {} }));
    let again = logins.remove(&adult1, |_| Ok(())).unwrap_err();
    assert_eq!(again.exit_code(), 4, "{again}");

    // One that was killed is finished by the same command.
    at.config
        .save(&json!({
            "profiles": { "adult2": {} },
            "profile_state": { "removing": ["adult2"] },
        }))
        .unwrap();
    assert_eq!(logins.claim(&at.name("adult2")).unwrap_err().exit_code(), 2);
    logins.remove(&at.name("adult2"), |_| Ok(())).unwrap();
    assert_eq!(config(&at)["profiles"], json!({}));
}

#[test]
fn a_config_type_that_drops_the_state_is_refused() {
    let at = TempLogins::new("uhc", &["adult1"]);
    let refused = Logins::new::<OldConfig>("uhc", &at.config, Some(&at.vault));
    assert!(refused.err().unwrap().to_string().contains("profile_state"));
    // A CLI whose config keeps every key it does not know needs no field.
    Logins::new::<Map<String, Value>>("uhc", &at.config, Some(&at.vault)).unwrap();
}
