//! The `profiles` subcommand: `list`, `add`, `rename` and `remove`.
//!
//! A CLI makes [`ProfilesCmd`] its `profiles` subcommand and calls [`run`]
//! with its [`ProfilesHost`]. One with commands of its own there flattens it:
//!
//! ```ignore
//! #[derive(Subcommand)]
//! pub enum MyProfilesCmd {
//!     #[command(flatten)]
//!     Shared(ProfilesCmd),
//!     /// Move the sign-ins from before profiles into <NAME>.
//!     Migrate { name: String },
//! }
//! ```
//!
//! | Command | `--json` | Refusals |
//! |---|---|---|
//! | `list` | `profile-list/v1` | |
//! | `add` | `profile-add/v1`: `profile`, `added` (`false` when it was configured already) | 2 |
//! | `rename` | `profile-change/v1`: `action` (`renamed`), `name`, `from` | 2 |
//! | `remove` | `profile-remove/v1`: `profile`, and the CLI's own fields | 4 unknown, 6 cannot ask |
//!
//! Text is for a person: the names are on stdout, one to a line, and every
//! other line is on stderr and left out by `--quiet`.

use clap::Subcommand;
use pk_cli_config::profile::{ProfileList, ProfileName};
use pk_cli_core::{confirm, output, CliError, CommonArgs};
use serde_json::{json, Map, Value};

use super::{unknown, Claim, Logins};

/// `<bin> profiles …`.
#[derive(Subcommand, Debug, Clone)]
pub enum ProfilesCmd {
    /// The configured profiles, by name (profile-list/v1).
    #[command(visible_alias = "ls")]
    List,
    /// Add a profile: 1 to 32 lowercase letters, digits, `-` or `_`,
    /// starting with a letter or a digit (profile-add/v1).
    Add { name: String },
    /// Rename a profile and all that is kept for it: its sign-ins, its
    /// labels and its browser profile (profile-change/v1). Run it again to
    /// finish one that stopped.
    Rename {
        /// The profile's name now.
        from: String,
        /// Its new name.
        to: String,
    },
    /// Remove a profile and all that is kept for it: its sign-ins, its labels
    /// and its browser profile (profile-remove/v1). Asks first; without a
    /// terminal it needs --force (exit 6).
    Remove {
        name: String,
        /// Do not ask.
        #[arg(long)]
        force: bool,
    },
}

/// What a removal did, in the CLI's own words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Forgotten {
    /// `profile-remove/v1`'s fields beside `profile` (`session_removed`).
    pub fields: Map<String, Value>,
    /// What was removed, after `removed profile <NAME>: `.
    pub said: String,
}

/// What differs between the CLIs.
pub trait ProfilesHost {
    /// What one profile is, as `one per …` reads: `member-site account`.
    fn account(&self) -> &str;

    /// The command that signs `name` in, without the binary: `auth login
    /// --browser --profile adult1`. `None` for a CLI with no sign-in.
    fn sign_in(&self, name: &ProfileName) -> Option<String>;

    /// Remove what is kept for the claimed profile, as `auth logout` does:
    /// each delete through [`Logins::forget`].
    fn forget(&self, logins: &Logins<'_>, claim: &Claim) -> Result<Forgotten, CliError>;

    /// The question `profiles remove` asks.
    fn remove_question(&self, name: &ProfileName) -> Result<String, CliError> {
        Ok(format!(
            "Remove profile {name} and all that is kept for it: its sign-ins, its labels and its \
             browser profile?"
        ))
    }

    /// Fields of the CLI's own in `profile-list/v1` (athena's
    /// `unassigned`).
    fn list_fields(&self) -> Result<Map<String, Value>, CliError> {
        Ok(Map::new())
    }

    /// `profiles list` as text, when there is a profile or a
    /// [`list_fields`](Self::list_fields).
    fn print_list(&self, list: &ProfileList) -> Result<(), CliError> {
        for p in &list.profiles {
            println!("{}", p.name);
        }
        Ok(())
    }
}

/// Run a `profiles` command and print its result.
pub fn run(
    cmd: &ProfilesCmd,
    logins: &Logins<'_>,
    host: &dyn ProfilesHost,
    common: &CommonArgs,
) -> Result<(), CliError> {
    let bin = logins.bin();
    let note = |line: &str| {
        if !common.quiet {
            eprintln!("{line}");
        }
    };
    match cmd {
        ProfilesCmd::List => {
            let list = logins.profiles()?.list();
            let fields = host.list_fields()?;
            let mut unfinished: Vec<String> = Vec::new();
            for p in &list.profiles {
                let refusal = logins.unfinished(&ProfileName::parse(&p.name)?)?;
                unfinished.extend(refusal.map(|e| e.to_string()));
            }
            if common.json {
                let mut value = serde_json::to_value(&list)
                    .map_err(|e| CliError::Other(format!("encoding the profiles: {e}")))?;
                if let Value::Object(map) = &mut value {
                    map.extend(fields);
                }
                output::json(&value);
            } else if list.profiles.is_empty() && fields.is_empty() {
                note(&format!(
                    "no profiles: `{bin} profiles add <NAME>`, one per {}",
                    host.account()
                ));
            } else {
                host.print_list(&list)?;
            }
            for line in unfinished {
                eprintln!("warning: {line}");
            }
        }
        ProfilesCmd::Add { name } => {
            let name = ProfileName::parse(name)?;
            let added = logins.add(&name)?;
            output::emit(
                common.json,
                "profile-add",
                json!({ "profile": name.as_str(), "added": added }),
                |_| {
                    note(&match (added, host.sign_in(&name)) {
                        (false, _) => format!("profile {name} is already configured"),
                        (true, None) => format!("added profile {name}"),
                        (true, Some(command)) => {
                            format!("added profile {name}; sign in with `{bin} {command}`")
                        }
                    })
                },
            );
        }
        ProfilesCmd::Rename { from, to } => {
            let (from, to) = (ProfileName::parse(from)?, ProfileName::parse(to)?);
            let renamed = logins.rename(&from, &to)?;
            if let (1.., Some(dir)) = (renamed.unreadable, logins.vault_dir()) {
                eprintln!(
                    "warning: {} file(s) in {} do not decrypt and were left; if one was profile \
                     `{from}`'s, sign in again as `{to}`",
                    renamed.unreadable,
                    dir.display()
                );
            }
            output::emit(
                common.json,
                "profile-change",
                json!({ "action": "renamed", "name": to.as_str(), "from": from.as_str() }),
                |_| note(&format!("renamed profile `{from}` to `{to}`")),
            );
        }
        ProfilesCmd::Remove { name, force } => {
            let name = ProfileName::parse(name)?;
            // Whether it can ask, before anything is read.
            confirm::require_confirmable(*force, common.interactive(), "remove a profile")?;
            if !logins.profiles()?.contains(&name) {
                // The new name of an unfinished rename.
                if let Some(refusal) = logins.unfinished(&name)? {
                    return Err(refusal);
                }
                return Err(unknown(bin, &name));
            }
            confirm::confirm(*force, &host.remove_question(&name)?)?;
            let done = logins.remove(&name, |claim| host.forget(logins, claim))?;
            let mut payload = json!({ "profile": name.as_str() });
            if let Value::Object(map) = &mut payload {
                map.extend(done.fields);
            }
            output::emit(common.json, "profile-remove", payload, |_| {
                note(&if done.said.is_empty() {
                    format!("removed profile {name}")
                } else {
                    format!("removed profile {name}: {}", done.said)
                })
            });
        }
    }
    Ok(())
}
