//! What a CLI keeps under a profile's name, and every change to it
//! (feature `logins`, `DESIGN.md` §1.1).
//!
//! A profile's sign-in is in up to four places: its vault entries
//! (`<profile>/…`), its Chrome profile, an index of the CLI's own, and its
//! entry in the config. [`Logins`] renames all four as one change that can be
//! run again after it stops, and holds every other change to the sign-in to
//! one rule: **while a rename or removal is unfinished, a command that would
//! change either name's sign-in is exit 2 and names the command that finishes
//! it.**
//!
//! A command that may change a sign-in takes a [`Claim`] on the profile
//! before it opens a browser, reads the vault or sends a request, and makes
//! each change through the `Logins` with it:
//!
//! | Command | Claim | Change |
//! |---|---|---|
//! | `auth login` | [`Logins::before_sign_in`] | [`Logins::store`] |
//! | a read that renews or writes back the session | [`Logins::claim`] | [`Logins::write_back`], or [`Logins::check`] in a renewal that holds the lock |
//! | `auth logout` | [`Logins::claim`] | [`Logins::forget`] |
//! | `auth reset` | none | [`Logins::forget_all`] |
//! | `profiles …` | none | [`profiles::run`] |
//!
//! Each change checks the claim again while it holds the CLI's refresh lock,
//! which a rename and a removal hold too. So a sign-in that took minutes
//! stores nothing when its profile was renamed or removed meanwhile, even if
//! the name has been given to another account since.
//!
//! The marks of an unfinished change are in the config
//! ([`ProfileState`]). A release of the CLI from before it used this module
//! neither writes nor obeys them.

pub mod profiles;

use std::path::Path;

use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::Vault;
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_config::ConfigStore;
use pk_cli_core::CliError;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Map, Value};

use crate::profile::state::{Pending, RawConfig, Recorded, STATE};
use crate::profile::ProfileState;

/// The Chrome profiles a CLI keeps per login. [`Chrome`] is the real one.
pub trait BrowserProfiles: Send + Sync {
    fn exists(&self, name: &ProfileName) -> Result<bool, CliError>;
    /// Move `from`'s to `to`; `false` when `from` has none. Refused, with
    /// nothing moved, while a Chrome has it open.
    fn rename(&self, from: &ProfileName, to: &ProfileName) -> Result<bool, CliError>;
}

/// An index of a CLI's own, keyed by profile (athena's `sessions.v2.json`).
pub trait SignInIndex: Send + Sync {
    /// Whether it has a row under `name`.
    fn has(&self, name: &ProfileName) -> Result<bool, CliError>;
    /// Give every row under `from` to `to`, in one write. With none left
    /// under `from` there is nothing to do.
    fn rename(&self, from: &ProfileName, to: &ProfileName) -> Result<(), CliError>;
}

/// `bin`'s Chrome profiles in the owner's data directory
/// (`pk_cli_browser::Launch::profile_name`).
#[cfg(feature = "browser")]
pub struct Chrome<'a>(pub &'a str);

#[cfg(feature = "browser")]
impl BrowserProfiles for Chrome<'_> {
    fn exists(&self, name: &ProfileName) -> Result<bool, CliError> {
        Ok(pk_cli_browser::named_profile_exists(self.0, name.as_str())?)
    }
    fn rename(&self, from: &ProfileName, to: &ProfileName) -> Result<bool, CliError> {
        Ok(pk_cli_browser::rename_named_profile(
            self.0,
            from.as_str(),
            to.as_str(),
        )?)
    }
}

/// A profile as a command found it: [`Logins::claim`].
#[derive(Clone, Debug)]
pub struct Claim {
    profile: ProfileName,
    named_at: Option<u64>,
    /// The removal this is part of.
    removing: bool,
}

impl Claim {
    pub fn profile(&self) -> &ProfileName {
        &self.profile
    }
}

/// What [`Logins::rename`] left for the command to say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Renamed {
    /// Files in the vault that do not decrypt. Whose they are cannot be
    /// told, so they were left.
    pub unreadable: usize,
}

/// What a CLI keeps per profile. See the [module docs](self).
pub struct Logins<'a> {
    bin: String,
    config: &'a ConfigStore,
    vault: Option<&'a Vault>,
    lock: RefreshLock,
    browser: Option<Box<dyn BrowserProfiles + 'a>>,
    index: Option<&'a dyn SignInIndex>,
}

impl<'a> Logins<'a> {
    /// `bin`'s: its config, whose type is `C`, and its vault, if it has one.
    /// The refresh lock is the `token-refresh.lock` beside the vault, which
    /// for the CLI's own vault is `RefreshLock::for_binary(bin)`.
    ///
    /// Fails when `C` would drop [`ProfileState`] from the config it writes.
    pub fn new<C: Serialize + DeserializeOwned>(
        bin: impl Into<String>,
        config: &'a ConfigStore,
        vault: Option<&'a Vault>,
    ) -> Result<Self, CliError> {
        let bin = bin.into();
        if !keeps_state::<C>() {
            return Err(CliError::Other(format!(
                "{bin}'s config type has no `{STATE}` field (pk_med_records::ProfileState), so \
                 its writes would drop the mark of an unfinished rename"
            )));
        }
        let lock = match vault {
            Some(vault) => RefreshLock::at(vault.dir().with_file_name("token-refresh.lock")),
            None => RefreshLock::for_binary(&bin)?,
        };
        Ok(Logins {
            bin,
            config,
            vault,
            lock,
            browser: None,
            index: None,
        })
    }

    /// The lock the CLI's renewals hold, when it is not the default one.
    pub fn with_lock(mut self, lock: RefreshLock) -> Self {
        self.lock = lock;
        self
    }

    /// The Chrome profiles its sign-ins keep ([`Chrome`]). Leave it out in a
    /// test run, so nothing looks at the owner's.
    pub fn with_browser(mut self, browser: impl BrowserProfiles + 'a) -> Self {
        self.browser = Some(Box::new(browser));
        self
    }

    /// The CLI's own index of its sign-ins.
    pub fn with_index(mut self, index: &'a dyn SignInIndex) -> Self {
        self.index = Some(index);
        self
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }

    /// The lock every change here holds.
    pub fn lock(&self) -> &RefreshLock {
        &self.lock
    }

    /// The configured profiles.
    pub fn profiles(&self) -> Result<Profiles, CliError> {
        Ok(Recorded::load(self.config)?.profiles)
    }

    /// Why `name`'s sign-in cannot be changed now: a rename or removal it is
    /// part of is unfinished. For a command that only reports, as a warning.
    pub fn unfinished(&self, name: &ProfileName) -> Result<Option<CliError>, CliError> {
        let state = Recorded::load(self.config)?.state;
        Ok(state.pending(name).map(|p| p.refusal(&self.bin)))
    }

    // ---------------------------------------------------- one sign-in

    /// Take `profile`, which `--profile` named, for a command that may change
    /// its sign-in. Exit 2 while a rename or removal of it is unfinished.
    /// Reads only the config. Call it before anything the command does.
    pub fn claim(&self, profile: &ProfileName) -> Result<Claim, CliError> {
        let now = Recorded::load(self.config)?;
        if let Some(pending) = now.state.pending(profile) {
            return Err(pending.refusal(&self.bin));
        }
        if !now.profiles.contains(profile) {
            return Err(self.gone(profile));
        }
        Ok(Claim {
            profile: profile.clone(),
            named_at: now.state.named_at.get(profile).copied(),
            removing: false,
        })
    }

    /// [`claim`](Self::claim) for `auth login`, which also checks the lock
    /// that [`store`](Self::store) needs. Call it before a browser opens or a
    /// secret is read.
    pub fn before_sign_in(&self, profile: &ProfileName) -> Result<Claim, CliError> {
        let claim = self.claim(profile)?;
        self.lock.before_signin()?;
        Ok(claim)
    }

    /// Whether `claim`'s profile is still the one it was: configured, not
    /// renamed, removed or replaced, with no change to it unfinished. For a
    /// write that already holds the lock; the other calls here check it
    /// themselves.
    pub fn check(&self, claim: &Claim) -> Result<(), CliError> {
        let now = Recorded::load(self.config)?;
        let profile = &claim.profile;
        match now.state.pending(profile) {
            Some(Pending::Remove(_)) if claim.removing => {}
            Some(pending) => return Err(pending.refusal(&self.bin)),
            None => {}
        }
        if now.profiles.contains(profile)
            && now.state.named_at.get(profile).copied() == claim.named_at
        {
            return Ok(());
        }
        Err(self.gone(profile))
    }

    fn gone(&self, profile: &ProfileName) -> CliError {
        CliError::Other(format!(
            "profile `{profile}` was renamed or removed while this command ran; its sign-in was \
             not changed"
        ))
        .with_remedy(format!(
            "`{} profiles list` shows the configured ones",
            self.bin
        ))
    }

    /// Store a new sign-in: `store` runs under the lock, and only when
    /// `claim` still holds. Everything the sign-in writes goes in it, an
    /// index row or a grant included.
    pub fn store<T>(
        &self,
        claim: &Claim,
        store: impl FnOnce() -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        self.lock.store_signin(|| {
            self.check(claim)?;
            store()
        })
    }

    /// Write back a session a read changed, under the lock and only when
    /// `claim` still holds.
    pub fn write_back<T>(
        &self,
        claim: &Claim,
        write: impl FnOnce() -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        self.lock.hold(|| {
            self.check(claim)?;
            write()
        })
    }

    /// Delete what the profile's sign-in keeps (`RefreshLock::forget`, so
    /// `delete` may run twice and must tolerate finding nothing). For `auth
    /// logout` and [`profiles::ProfilesHost::forget`].
    pub fn forget<T>(
        &self,
        claim: &Claim,
        delete: impl Fn() -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        self.lock.forget(|| {
            self.check(claim)?;
            delete()
        })
    }

    /// Delete every profile's sign-in, for `auth reset`. It runs during an
    /// unfinished rename too: it leaves neither name one, and with a lost key
    /// it is what lets the rename finish.
    pub fn forget_all<T>(&self, delete: impl Fn() -> Result<T, CliError>) -> Result<T, CliError> {
        self.lock.forget(delete)
    }

    // ------------------------------------------------------- profiles

    /// One locked change to the profiles and their state. Every other key of
    /// the config stays as it is.
    fn update<R>(
        &self,
        change: impl FnOnce(&mut Recorded) -> Result<R, CliError>,
    ) -> Result<R, CliError> {
        self.config.update(|config: &mut RawConfig| {
            let before = Recorded::of(config)?;
            let mut now = before.clone();
            let done = change(&mut now)?;
            now.put(&before, config)?;
            Ok(done)
        })
    }

    /// Add `name`; `false` when it is configured already.
    pub fn add(&self, name: &ProfileName) -> Result<bool, CliError> {
        self.update(|now| {
            if let Some(pending) = now.state.pending(name) {
                return Err(pending.refusal(&self.bin));
            }
            let added = now.profiles.add(name.clone());
            if added {
                now.state.named(name);
            }
            Ok(added)
        })
    }

    /// Rename a profile and all it keeps: its Chrome profile, its vault
    /// entries, its index rows, then its config entry.
    ///
    /// Everything that could refuse it is checked first, and nothing is
    /// changed by a refusal: `from` must be configured, `to` must not, and
    /// nothing may be kept under `to`, whose sign-in would otherwise become
    /// `from`'s. Then the rename is marked in the config before anything
    /// moves, and one config write commits the new name and clears the mark.
    /// Stopped in between, the same rename finishes it, and nothing else
    /// changes either name ([module docs](self)).
    pub fn rename(&self, from: &ProfileName, to: &ProfileName) -> Result<Renamed, CliError> {
        self.may_rename(from, to, &Recorded::load(self.config)?)?;
        // The keychain may ask for the vault's key. It is asked before the
        // lock is taken, and an unanswered dialog leaves nothing begun.
        if let Some(vault) = self.vault {
            vault.list()?;
        }
        self.lock.hold(|| {
            let resuming = self.may_rename(from, to, &Recorded::load(self.config)?)?;
            if !resuming {
                self.refuse_kept(to)?;
                self.update(|now| {
                    self.may_rename(from, to, now)?;
                    now.state.renaming.insert(from.clone(), to.clone());
                    Ok(())
                })?;
            }
            if let Some(browser) = &self.browser {
                if let Err(refused) = browser.rename(from, to) {
                    if resuming {
                        return Err(self.stopped(refused, from, to));
                    }
                    // The first move: nothing has changed, so nothing is
                    // left to finish.
                    self.update(|now| {
                        now.state.renaming.remove(from);
                        Ok(())
                    })
                    .map_err(|e| self.stopped(e, from, to))?;
                    return Err(refused);
                }
            }
            self.move_the_rest(from, to)
                .map_err(|e| self.stopped(e, from, to))
        })
    }

    /// Whether `from` may be renamed to `to`, and whether that is under way.
    fn may_rename(
        &self,
        from: &ProfileName,
        to: &ProfileName,
        now: &Recorded,
    ) -> Result<bool, CliError> {
        let wanted = Pending::Rename {
            from: from.clone(),
            to: to.clone(),
        };
        for name in [from, to] {
            match now.state.pending(name) {
                Some(pending) if pending == wanted => return Ok(true),
                Some(other) => return Err(other.refusal(&self.bin)),
                None => {}
            }
        }
        now.profiles.clone().rename(from, to)?;
        Ok(false)
    }

    /// Refuse a name something is kept under already. No profile lists it
    /// (a config of another `--config`, or one made anew, does not), so it
    /// is someone's sign-in this config does not know.
    fn refuse_kept(&self, to: &ProfileName) -> Result<(), CliError> {
        let entry = format!("{to}/");
        let what = if match self.vault {
            Some(vault) => vault.names()?.iter().any(|n| n.starts_with(&entry)),
            None => false,
        } {
            "a sign-in is"
        } else if match &self.browser {
            Some(browser) => browser.exists(to)?,
            None => false,
        } {
            "a browser profile is"
        } else if match self.index {
            Some(index) => index.has(to)?,
            None => false,
        } {
            "an index entry is"
        } else {
            return Ok(());
        };
        let bin = &self.bin;
        Err(CliError::Usage(format!(
            "{what} already kept under the name `{to}`, which is not a configured profile; \
             nothing was renamed"
        ))
        .with_remedy(format!(
            "rename to another name, or, if that sign-in is not wanted, remove it with `{bin} \
             profiles add {to}` and `{bin} profiles remove {to}`, then rename again"
        )))
    }

    /// The vault, the index and the config. Each step finds nothing to do
    /// once it is done.
    fn move_the_rest(&self, from: &ProfileName, to: &ProfileName) -> Result<Renamed, CliError> {
        let mut renamed = Renamed::default();
        if let Some(vault) = self.vault {
            // Nothing was under `to` when this rename began, so an entry
            // there is its own copy. One that differs from its source is
            // older: a release without the mark renewed the source since.
            let names = vault.names()?;
            let (ours, theirs) = (format!("{from}/"), format!("{to}/"));
            for source in names.iter().filter(|n| n.starts_with(&ours)) {
                let copy = format!("{theirs}{}", &source[ours.len()..]);
                if names.contains(&copy) {
                    vault.delete(&copy)?;
                }
            }
            renamed.unreadable = vault.rename_profile(from.as_str(), to.as_str())?.unreadable;
        }
        if let Some(index) = self.index {
            index.rename(from, to)?;
        }
        self.update(|now| {
            match (now.profiles.contains(from), now.profiles.contains(to)) {
                (true, false) => now.profiles.rename(from, to)?,
                (false, true) => {}
                // Only a release without the mark adds or removes either
                // meanwhile.
                (true, true) => {
                    let added: Map<String, Value> = now.profiles.settings(to)?;
                    if !added.is_empty() {
                        return Err(CliError::Other(format!(
                            "profile `{to}` was added meanwhile, with settings of its own"
                        ))
                        .with_remedy(format!(
                            "remove `{to}` from {}",
                            self.config.path()?.display()
                        )));
                    }
                    now.profiles.remove(to);
                    now.profiles.rename(from, to)?;
                }
                (false, false) => {
                    now.profiles.add(to.clone());
                }
            }
            now.state.renaming.remove(from);
            now.state.ended(from);
            now.state.named(to);
            Ok(())
        })?;
        Ok(renamed)
    }

    /// `e`, which stopped a rename that has begun, with the way on.
    fn stopped(&self, e: CliError, from: &ProfileName, to: &ProfileName) -> CliError {
        let again = format!(
            "run `{} profiles rename {from} {to}` again to finish the rename",
            self.bin
        );
        let remedy = match e.remedy() {
            Some(first) => format!("{first}; then {again}"),
            None => again,
        };
        e.with_remedy(remedy)
    }

    /// Remove a profile: what it keeps, through `forget`, then its config
    /// entry. It is marked in the config first, so no sign-in is stored
    /// under the name meanwhile. `forget` runs without the lock, since a
    /// logout takes it and may send a request; it makes its deletes through
    /// [`forget`](Self::forget) with the claim it is given.
    ///
    /// When `forget` fails the mark is cleared and the profile stays, so it
    /// can be removed again or signed in again.
    pub fn remove<T>(
        &self,
        name: &ProfileName,
        forget: impl FnOnce(&Claim) -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        let claim = self.lock.hold(|| {
            self.update(|now| {
                match now.state.pending(name) {
                    // One that stopped; this finishes it.
                    Some(Pending::Remove(_)) | None => {}
                    Some(rename) => return Err(rename.refusal(&self.bin)),
                }
                if !now.profiles.contains(name) {
                    return Err(unknown(&self.bin, name));
                }
                now.state.removing.insert(name.clone());
                Ok(Claim {
                    profile: name.clone(),
                    named_at: now.state.named_at.get(name).copied(),
                    removing: true,
                })
            })
        })?;
        let forgotten = forget(&claim);
        self.lock.hold(|| {
            self.update(|now| {
                now.state.removing.remove(name);
                let same = now.state.named_at.get(name).copied() == claim.named_at;
                if forgotten.is_ok() && same && now.profiles.remove(name) {
                    now.state.ended(name);
                }
                Ok(())
            })
        })?;
        forgotten
    }

    /// The vault's folder, for a message.
    fn vault_dir(&self) -> Option<&Path> {
        self.vault.map(Vault::dir)
    }
}

/// `profiles remove` of a name that is not configured: exit 4.
fn unknown(bin: &str, name: &ProfileName) -> CliError {
    CliError::NotFound(format!("no profile `{name}`"))
        .with_remedy(format!("`{bin} profiles list` shows the configured ones"))
}

/// Whether a config of type `C` read and written back keeps the state.
fn keeps_state<C: Serialize + DeserializeOwned>() -> bool {
    let state = ProfileState {
        changes: 1,
        ..ProfileState::default()
    };
    let Ok(state) = serde_json::to_value(state) else {
        return false;
    };
    let config = json!({ "profiles": {}, STATE: state.clone() });
    serde_json::from_value::<C>(config)
        .ok()
        .and_then(|c| serde_json::to_value(c).ok())
        .is_some_and(|back| back.get(STATE) == Some(&state))
}
