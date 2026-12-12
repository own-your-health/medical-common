//! What a CLI's config records about a change to its profiles that takes
//! more than one step.

use std::collections::{BTreeMap, BTreeSet};

use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_config::ConfigStore;
use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The config key of the [`Profiles`].
const PROFILES: &str = "profiles";
/// The config key of the [`ProfileState`].
pub(crate) const STATE: &str = "profile_state";

/// The renames and removals under way, kept in the CLI's config beside
/// `profiles` so that one config write commits a rename and clears its mark:
///
/// ```ignore
/// #[serde(default, skip_serializing_if = "ProfileState::is_empty")]
/// pub profile_state: ProfileState,
/// ```
///
/// Only [`Logins`](crate::logins::Logins) changes it. The field is there so
/// the CLI's own config writes keep it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileState {
    /// The renames begun and not finished, old name to new.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) renaming: BTreeMap<ProfileName, ProfileName>,
    /// The removals begun and not finished.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) removing: BTreeSet<ProfileName>,
    /// How many renames and removals there have been.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) changes: u64,
    /// `changes` when a profile got its name, for those named after the first
    /// change. It tells a profile from an earlier one of the same name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) named_at: BTreeMap<ProfileName, u64>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A rename or removal that has begun.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pending {
    Rename { from: ProfileName, to: ProfileName },
    Remove(ProfileName),
}

impl ProfileState {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The change under way that `name` is part of.
    pub(crate) fn pending(&self, name: &ProfileName) -> Option<Pending> {
        if self.removing.contains(name) {
            return Some(Pending::Remove(name.clone()));
        }
        self.renaming
            .iter()
            .find(|(from, to)| *from == name || *to == name)
            .map(|(from, to)| Pending::Rename {
                from: from.clone(),
                to: to.clone(),
            })
    }

    /// `name` is a new profile's, whatever had it before.
    #[cfg_attr(not(feature = "logins"), allow(dead_code))]
    pub(crate) fn named(&mut self, name: &ProfileName) {
        if self.changes > 0 {
            self.named_at.insert(name.clone(), self.changes);
        }
    }

    /// `name` is no longer a profile's.
    #[cfg_attr(not(feature = "logins"), allow(dead_code))]
    pub(crate) fn ended(&mut self, name: &ProfileName) {
        self.changes += 1;
        self.named_at.remove(name);
    }
}

impl Pending {
    /// The command that finishes it.
    pub(crate) fn finish(&self, bin: &str) -> String {
        match self {
            Pending::Rename { from, to } => format!("{bin} profiles rename {from} {to}"),
            Pending::Remove(name) => format!("{bin} profiles remove {name} --force"),
        }
    }

    /// The refusal of a command that would change either name's sign-in.
    pub(crate) fn refusal(&self, bin: &str) -> CliError {
        CliError::Usage(match self {
            Pending::Rename { from, to } => {
                format!("the rename of profile `{from}` to `{to}` is not finished")
            }
            Pending::Remove(name) => format!("the removal of profile `{name}` is not finished"),
        })
        .with_remedy(format!("finish it first: `{}`", self.finish(bin)))
    }
}

/// The two config keys, read out of any CLI's config.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Recorded {
    pub profiles: Profiles,
    pub state: ProfileState,
}

/// A CLI's config as the JSON object it is, so a write here keeps every key
/// of the CLI's own.
pub(crate) type RawConfig = Map<String, Value>;

impl Recorded {
    pub fn load(store: &ConfigStore) -> Result<Self, CliError> {
        Self::of(&store.load::<RawConfig>()?)
    }

    pub fn of(config: &RawConfig) -> Result<Self, CliError> {
        fn field<T: Default + serde::de::DeserializeOwned>(
            config: &RawConfig,
            key: &str,
        ) -> Result<T, CliError> {
            match config.get(key) {
                None | Some(Value::Null) => Ok(T::default()),
                Some(v) => T::deserialize(v).map_err(|e| {
                    CliError::Other(format!("the config's `{key}` does not read: {e}"))
                }),
            }
        }
        Ok(Recorded {
            profiles: field(config, PROFILES)?,
            state: field(config, STATE)?,
        })
    }

    /// Put what changed since `before` into `config`.
    #[cfg_attr(not(feature = "logins"), allow(dead_code))]
    pub fn put(&self, before: &Recorded, config: &mut RawConfig) -> Result<(), CliError> {
        let encode = |e| CliError::Other(format!("encoding the profiles: {e}"));
        if self.profiles != before.profiles {
            let value = serde_json::to_value(&self.profiles).map_err(encode)?;
            config.insert(PROFILES.into(), value);
        }
        if self.state != before.state {
            if self.state.is_empty() {
                config.shift_remove(STATE);
            } else {
                let value = serde_json::to_value(&self.state).map_err(encode)?;
                config.insert(STATE.into(), value);
            }
        }
        Ok(())
    }
}
