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
//! `profiles remove` deletes them with `Vault::remove_owned`.
//!
//! A CLI's other secrets share the vault: name them with a leading `_`
//! (`_client-secret`), which no storage name has, so a profile's listing,
//! `profiles remove` and `profiles leftovers` never touch them.

use pk_cli_auth::profile::store_renewal;
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{KeyStore, Migration, Vault};
use pk_cli_config::profile::{Profiles, StoredProfile};
use pk_cli_core::CliError;
use pk_cli_secrets::Secret;

use crate::session::{decode_session, encode_session, without_account, SessionStore, SmartSession};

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
}

/// The vault's errors name an entry's file, never its name or a value, so
/// they pass through as they are.
impl SessionStore for ProfileSessions<'_> {
    fn load(&self, account: &str) -> Result<Option<SmartSession>, CliError> {
        let Some(text) = self.vault.get(&self.entry_name(account)?)? else {
            return Ok(None);
        };
        decode_session(text.expose()).map(Some)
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
///   kept and the item deleted (`kept`). An item that does not read loses;
/// - only the profile's copy, or neither: nothing to do (`kept`, `absent`).
///
/// A failure leaves the old item in place, so a second run picks up where
/// the first stopped. A run with nothing left to move only looks up items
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
    let held = to.vault.get(&name)?;
    let Some(item) = from.get(account)? else {
        if held.is_some() {
            done.kept += 1;
        } else {
            done.absent += 1;
        }
        return Ok(());
    };
    if let Some(held) = held {
        let obtained = |text: &Secret| {
            decode_session(text.expose())
                .ok()
                .map(|s| s.tokens.obtained_at)
        };
        let item_is_newer = match (obtained(&item), obtained(&held)) {
            (Some(item), Some(held)) => item > held,
            (Some(_), None) => true,
            (None, _) => false,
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
