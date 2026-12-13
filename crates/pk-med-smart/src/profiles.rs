//! Sessions kept per profile, in the CLI's vault.
//!
//! A profile is one login (`adult1`), named by the owner and kept in the
//! CLI's local config (`pk_cli_config::profile`). Its sessions live in the
//! CLI's [`Vault`] (`pk_cli_auth::vault`), one entry per organization and
//! patient, named `<storage name>/<organization>/<patient>`. The storage
//! name is the profile's ([`StoredProfile::storage`]): a rename leaves it,
//! and a new profile never has an earlier one's. The whole CLI then reads
//! one keychain item, the vault's key, so a new or upgraded binary asks
//! macOS once rather than once per sign-in.
//!
//! [`ProfileSessions`] is a [`SessionStore`]: the CLI hands it to a
//! [`Renewer`](crate::Renewer) and stores a sign-in through it, with the same
//! [`account`](crate::account) strings as before. [`migrate_sessions`] moves
//! sessions kept the old way, one keychain item each, into a profile.
//!
//! A CLI whose server has a revocation endpoint ends a sign-in with
//! [`ProfileSessions::sign_out`] and [`ProfileSessions::remove`]. Without one,
//! `auth logout` deletes it inside `RefreshLock::forget`, and `profiles remove`
//! with `Vault::remove_owned`.
//!
//! A CLI's other secrets share the vault: name them with a leading `_`
//! (`_client-secret`), which no storage name has, so a profile's listing,
//! `profiles remove` and `profiles leftovers` never touch them.

use std::cell::Cell;

use pk_cli_auth::profile::store_renewal;
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::sign_out::{ForgetBrowser, SignOut, SignedOut};
use pk_cli_auth::vault::{Held, KeyStore, Migration, Vault, KEY_UNUSABLE};
use pk_cli_config::profile::command::DropEntry;
use pk_cli_config::profile::{Profiles, StoredProfile};
use pk_cli_core::CliError;
use pk_cli_secrets::Secret;

use crate::session::{encode_session, held_session, without_account, SessionStore, SmartSession};

/// The prefix of an [`account`](crate::account); a profile's entry has its
/// storage name in its place.
const ACCOUNT_PREFIX: &str = "smart/";

/// One profile's sessions in the CLI's vault. See the [module docs](self).
///
/// A profile can be removed while a command runs as it. Each
/// [`save`](SessionStore::save) reads the configured profiles again and
/// stores nothing for one that is gone, even if a profile of its name was
/// added since (`Profiles::holder`), and a [`Renewer`](crate::Renewer) asks
/// the same before it spends a refresh token. That settles it only while the
/// refresh lock is held, which `profiles remove` holds as it deletes
/// (`RefreshLock::forget_then`). A `Renewer` and [`migrate_sessions`] hold
/// it; a sign-in is stored with `lock.store_signin(|| sessions.save(&s))`.
pub struct ProfileSessions<'v> {
    vault: &'v Vault,
    profile: StoredProfile,
    configured: Box<dyn Fn() -> Result<Profiles, CliError> + Send + Sync + 'v>,
}

impl<'v> ProfileSessions<'v> {
    /// `profile` as the command read it before any work, and `configured`,
    /// which reads the config's profiles as they are when it is called:
    /// `move || Ok(store.load::<Config>()?.profiles)`.
    pub fn new(
        vault: &'v Vault,
        profile: StoredProfile,
        configured: impl Fn() -> Result<Profiles, CliError> + Send + Sync + 'v,
    ) -> Self {
        Self {
            vault,
            profile,
            configured: Box::new(configured),
        }
    }

    pub fn profile(&self) -> &StoredProfile {
        &self.profile
    }

    /// The vault entry of `account`: `<storage name>/<organization>/<patient>`.
    pub fn entry_name(&self, account: &str) -> Result<String, CliError> {
        let rest = account.strip_prefix(ACCOUNT_PREFIX).ok_or_else(|| {
            CliError::Other("a session account must be one `pk_med_smart::account` made".into())
        })?;
        Ok(self.profile.storage().entry(rest))
    }

    /// The accounts this profile keeps a session for, sorted. Reads the
    /// vault's key when the vault has any entry.
    pub fn accounts(&self) -> Result<Vec<String>, CliError> {
        let prefix = self.profile.storage().entry("");
        Ok(self
            .vault
            .names()?
            .into_iter()
            .filter_map(|name| {
                name.strip_prefix(&prefix)
                    .map(|rest| format!("{ACCOUNT_PREFIX}{rest}"))
            })
            .collect())
    }

    /// Whether a sign-in could be stored, asked before the window opens: the
    /// profile is still there, and the keychain gives the vault's key
    /// (`Vault::before_signin`). Ask `RefreshLock::before_signin` too.
    pub fn before_signin(&self) -> Result<(), CliError> {
        self.may_save()?;
        self.vault.before_signin()
    }

    /// `auth logout` of the sign-in at `account`: ended at the server while it
    /// is still stored, then deleted under `lock`, and whatever a renewal or
    /// another sign-in stored meanwhile is deleted and ended too, each once
    /// (cli-common's `SignOut`, whose order and errors these are).
    ///
    /// `end` revokes one session, best effort with its own warning, and answers
    /// whether the server confirmed it. `also` deletes what else the CLI keeps
    /// for the sign-in (an index row), after the entry and under the lock; it
    /// can run twice. A key that is not given, or a session a newer release
    /// wrote, is an error with nothing ended or deleted. A lost session is
    /// deleted unrevoked: say each [`SignedOut::lost`], and an
    /// [`SignedOut::ended`] of `Some(false)`.
    pub fn sign_out(
        &self,
        lock: &RefreshLock,
        account: &str,
        end: &dyn Fn(&SmartSession) -> bool,
        also: &dyn Fn() -> Result<(), CliError>,
    ) -> Result<SignedOut, CliError> {
        SignOut {
            lock,
            read: &|| Ok(vec![self.held(account)?]),
            delete: &|| {
                let gone = self.delete(account)?;
                also().map(|()| gone)
            },
            same: &SmartSession::same_sign_in,
            end,
        }
        .logout(None)
    }

    /// `ProfileHost::remove_data`: every sign-in of the profile ended and
    /// deleted as [`sign_out`](Self::sign_out) does it, with the rest of what
    /// the profile owns in the vault, its browser profile (`forget_browser`),
    /// and last its config entry (`drop_entry`).
    ///
    /// The entries' names are sealed with the vault's key, so with the key
    /// lost this is an error ([`KEY_UNUSABLE`]) with nothing changed: the CLI's
    /// `auth reset` is the way out.
    pub fn remove(
        &self,
        lock: &RefreshLock,
        end: &dyn Fn(&SmartSession) -> bool,
        also: &dyn Fn() -> Result<(), CliError>,
        forget_browser: Option<ForgetBrowser<'_>>,
        drop_entry: DropEntry<'_>,
    ) -> Result<ProfileRemoved, CliError> {
        let unreadable = Cell::new(0);
        let signed_out = SignOut {
            lock,
            read: &|| self.accounts()?.iter().map(|a| self.held(a)).collect(),
            delete: &|| {
                let gone = self.vault.remove_owned(&self.profile)?;
                unreadable.set(gone.unreadable);
                also().map(|()| gone.removed > 0)
            },
            same: &SmartSession::same_sign_in,
            end,
        }
        .remove(forget_browser, drop_entry)?;
        Ok(ProfileRemoved {
            signed_out,
            unreadable: unreadable.get(),
        })
    }
}

/// What [`ProfileSessions::remove`] did.
#[derive(Debug)]
#[non_exhaustive]
pub struct ProfileRemoved {
    pub signed_out: SignedOut,
    /// Files in the vault that do not decrypt, left in place: they name no
    /// profile, and one may have been a sign-in of this one.
    pub unreadable: usize,
}

/// The vault's errors name an entry's file, never its name or a value, so
/// they pass through as they are.
impl SessionStore for ProfileSessions<'_> {
    fn held(&self, account: &str) -> Result<Held<SmartSession>, CliError> {
        held_session(self.vault.get(&self.entry_name(account)?))
    }

    fn save(&self, session: &SmartSession) -> Result<(), CliError> {
        let name = self.entry_name(&session.account())?;
        let session = encode_session(session)?;
        store_renewal(&self.configured, &self.profile, |_| {
            self.vault.put(&name, &session)
        })
    }

    fn delete(&self, account: &str) -> Result<bool, CliError> {
        self.vault.delete(&self.entry_name(account)?)
    }

    fn may_save(&self) -> Result<(), CliError> {
        (self.configured)()?.holder(&self.profile).map(drop)
    }

    /// The entry's file is there. Reads no keychain item.
    fn may_be_stored(&self, account: &str) -> Result<bool, CliError> {
        self.vault.contains(&self.entry_name(account)?)
    }
}

/// Move the sessions at `accounts` from `from` (the keychain, one item each:
/// `CredentialStore::for_binary(bin)`) into `to`, a profile's sessions,
/// holding `lock` (the CLI's refresh lock) throughout, so no renewal writes
/// either side meanwhile. Nothing goes over the network and nothing needs
/// the patient's approval. An item's text is copied as it is.
///
/// Per account:
/// - only the old item: it is written to the profile, read back and
///   compared, and only then deleted (`moved`);
/// - both: the newer sign-in wins, by when its tokens were obtained. An old
///   item newer than the profile's copy (signed in again after a downgrade)
///   replaces it the same way (`moved`); otherwise the profile's copy is
///   kept and the item deleted (`kept`). One that does not read loses, the
///   profile's damaged entry too;
/// - only the profile's copy, or neither: nothing to do (`kept`, `absent`).
///
/// A failure leaves the old item in place, so a second run picks up where
/// the first stopped. So does a keychain that does not give an item or the
/// vault's key, and a session on either side that a newer release wrote. A run with nothing left to move only looks up items
/// that are gone, which raises no dialog. An error names no patient.
///
/// Each old item read by a newly built binary costs one macOS dialog, once.
/// Delete test and sandbox items beforehand (`security
/// delete-generic-password -s piekstra.<bin> -a <account>`, which raises
/// none) rather than move them. A downgrade past the move finds no sign-in.
///
/// Check a new profile's name (`pk_cli_config`'s `check_new_name`), add the
/// profile to the config first and read it with `Profiles::stored`:
/// one that is not there when `lock` is taken moves nothing. Do not call
/// this while holding `lock`: it is not re-entrant.
pub fn migrate_sessions(
    from: &dyn KeyStore,
    to: &ProfileSessions<'_>,
    accounts: &[String],
    lock: &RefreshLock,
) -> Result<Migration, CliError> {
    lock.hold(|| {
        to.may_save()?;
        let mut done = Migration::default();
        for account in accounts {
            migrate_one(from, to, account, &mut done).map_err(|e| without_account(e, account))?;
        }
        Ok(done)
    })
}

fn migrate_one(
    from: &dyn KeyStore,
    to: &ProfileSessions<'_>,
    account: &str,
    done: &mut Migration,
) -> Result<(), CliError> {
    let name = to.entry_name(account)?;
    let held = to.held(account)?;
    // No session can be written while the key is lost.
    if let Held::Lost(e) = &held {
        if e.reason() == Some(KEY_UNUSABLE) {
            return Err(e.clone());
        }
    }
    let Some(item) = from.get(account)? else {
        match held {
            Held::Nothing => done.absent += 1,
            Held::Is(_) | Held::Lost(_) => done.kept += 1,
        }
        return Ok(());
    };
    // Before anything is written or deleted: one a newer release wrote stops
    // the move, whatever the profile holds.
    let parsed = held_session(Ok(Some(copy(&item))))?;
    if !matches!(held, Held::Nothing) {
        let item_is_newer = match (parsed, held) {
            (Held::Is(item), Held::Is(held)) => item.tokens.obtained_at > held.tokens.obtained_at,
            (Held::Is(_), _) => true,
            _ => false,
        };
        if !item_is_newer {
            from.delete(account)?;
            done.kept += 1;
            return Ok(());
        }
    }
    to.vault.put(&name, &item)?;
    let same = to
        .vault
        .get(&name)?
        .is_some_and(|back| back.expose() == item.expose());
    if !same {
        return Err(CliError::Other(
            "a session written to the vault did not read back the same; the keychain item is kept"
                .into(),
        ));
    }
    from.delete(account)?;
    done.moved += 1;
    Ok(())
}

fn copy(secret: &Secret) -> Secret {
    Secret::new(secret.expose())
}
