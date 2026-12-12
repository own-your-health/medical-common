//! Which source a command reads, and the flags that name it.

use std::fmt;
use std::marker::PhantomData;
use std::path::PathBuf;

use clap::{Arg, ArgMatches, Command};
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_config::ConfigStore;
use pk_cli_core::CliError;

use super::state::{Pending, ProfileState, Recorded};
use super::{require_profile, EarlierSignIns};

/// What a CLI adds to the flags' help, each a sentence or more of its own:
///
/// ```ignore
/// pub struct Help;
/// impl FlagHelp for Help {
///     const PROFILE: &'static str = "Sign in with `uhc auth login --browser --profile <NAME>`.";
///     const FILES: &'static str = "They are the EOB statement PDFs from myuhc.com.";
/// }
/// ```
pub trait FlagHelp {
    /// After `--profile`'s help.
    const PROFILE: &'static str = "";
    /// After `--files`' help.
    const FILES: &'static str = "";
    /// An older name of `--files` the CLI still takes (`dir`).
    const FILES_ALIAS: Option<&'static str> = None;
}

/// No sentence of its own.
pub struct NoHelp;
impl FlagHelp for NoHelp {}

/// The global `--profile <NAME>` of a CLI whose only source is a login,
/// flattened into its top-level arguments. It reads no variable and has no
/// default. [`Configured::require`] checks it.
pub struct ProfileFlag<H = NoHelp> {
    pub profile: Option<String>,
    help: PhantomData<fn() -> H>,
}

/// The global `--profile <NAME>` and `--files <DIR>` of a CLI that reads
/// downloaded files as well as a login, flattened into its top-level
/// arguments. Neither reads a variable or has a default.
/// [`require_source`] checks them.
pub struct SourceFlags<H = NoHelp> {
    pub profile: Option<String>,
    pub files: Option<PathBuf>,
    help: PhantomData<fn() -> H>,
}

const FIRST: &str = "Add a profile with `profiles add <NAME>`, then sign it in with \
                     `auth login --profile <NAME>`; `profiles list` names them.";

fn profile_arg<H: FlagHelp>(takes: &str) -> Arg {
    Arg::new("profile")
        .long("profile")
        .global(true)
        .value_name("NAME")
        .help(sentences(
            &format!(
                "The login this command signs in as, one profile per account. {takes} {FIRST}"
            ),
            H::PROFILE,
        ))
}

fn files_arg<H: FlagHelp>() -> Arg {
    let arg = Arg::new("files")
        .long("files")
        .global(true)
        .value_name("DIR")
        .value_parser(clap::value_parser!(PathBuf))
        .help(sentences(
            "Read the files downloaded into this folder, with no sign-in. A command that reads \
             records takes this or --profile, never both. There is no default.",
            H::FILES,
        ));
    match H::FILES_ALIAS {
        Some(alias) => arg.visible_alias(alias),
        None => arg,
    }
}

fn sentences(ours: &str, theirs: &str) -> String {
    format!("{ours} {theirs}").trim_end().to_string()
}

fn given<T: Clone + Send + Sync + 'static>(matches: &mut ArgMatches, id: &str) -> Option<T> {
    matches.remove_one::<T>(id)
}

impl<H: FlagHelp> clap::Args for ProfileFlag<H> {
    fn augment_args(cmd: Command) -> Command {
        cmd.arg(profile_arg::<H>(
            "Every command that uses a sign-in or reads records requires it; there is no default.",
        ))
    }
    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

impl<H: FlagHelp> clap::Args for SourceFlags<H> {
    fn augment_args(cmd: Command) -> Command {
        cmd.arg(profile_arg::<H>(
            "A command that reads records takes this or --files; one about the sign-in itself \
             takes only this. There is no default.",
        ))
        .arg(files_arg::<H>())
    }
    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

impl<H> clap::FromArgMatches for ProfileFlag<H> {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Self::from_arg_matches_mut(&mut matches.clone())
    }
    fn from_arg_matches_mut(matches: &mut ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self::new(given(matches, "profile")))
    }
    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl<H> clap::FromArgMatches for SourceFlags<H> {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Self::from_arg_matches_mut(&mut matches.clone())
    }
    fn from_arg_matches_mut(matches: &mut ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self::new(
            given(matches, "profile"),
            given(matches, "files"),
        ))
    }
    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl<H> fmt::Debug for ProfileFlag<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileFlag")
            .field("profile", &self.profile)
            .finish()
    }
}

impl<H> fmt::Debug for SourceFlags<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceFlags")
            .field("profile", &self.profile)
            .field("files", &self.files)
            .finish()
    }
}

impl<H> ProfileFlag<H> {
    pub fn new(profile: Option<String>) -> Self {
        Self {
            profile,
            help: PhantomData,
        }
    }

    /// For a command that uses no sign-in: `--profile` is exit 2. `command`
    /// is its path (`config show`).
    pub fn refuse(&self, bin: &str, command: &str) -> Result<(), CliError> {
        refuse_profile(self.profile.as_deref(), bin, command)
    }
}

impl<H> SourceFlags<H> {
    pub fn new(profile: Option<String>, files: Option<PathBuf>) -> Self {
        Self {
            profile,
            files,
            help: PhantomData,
        }
    }

    /// The profile of a command about the sign-in itself (`auth login`,
    /// `patients label`, `api`): `--files` is exit 2.
    pub fn login(&self, configured: &Configured) -> Result<ProfileName, CliError> {
        if self.files.is_some() {
            return Err(CliError::Usage(
                "this command is about a sign-in and takes --profile; --files reads downloaded \
                 files and has none"
                    .into(),
            ));
        }
        configured.require(self.profile.as_deref())
    }

    /// The folder of a command that reads only files (`import check`).
    /// `what` is what the owner downloads into it.
    pub fn files(&self, bin: &str, command: &str, what: &str) -> Result<PathBuf, CliError> {
        self.refuse(bin, command)?;
        self.files.clone().ok_or_else(|| {
            CliError::Usage(format!(
                "`{bin} {command}` needs `--files <DIR>`: the folder of {what}"
            ))
        })
    }

    /// For a command that uses no sign-in: `--profile` is exit 2.
    pub fn refuse(&self, bin: &str, command: &str) -> Result<(), CliError> {
        refuse_profile(self.profile.as_deref(), bin, command)
    }
}

fn refuse_profile(given: Option<&str>, bin: &str, command: &str) -> Result<(), CliError> {
    match given {
        Some(_) => Err(CliError::Usage(format!(
            "`{bin} {command}` needs no sign-in and takes no --profile"
        ))),
        None => Ok(()),
    }
}

/// The profiles in a CLI's config, to check a flag against.
#[derive(Clone, Debug)]
pub struct Configured {
    bin: String,
    earlier: EarlierSignIns,
    profiles: Profiles,
    state: ProfileState,
}

impl Configured {
    /// Read them from `store`. No keychain and no network.
    pub fn load(
        bin: impl Into<String>,
        store: &ConfigStore,
        earlier: EarlierSignIns,
    ) -> Result<Self, CliError> {
        let Recorded { profiles, state } = Recorded::load(store)?;
        Ok(Self {
            bin: bin.into(),
            earlier,
            profiles,
            state,
        })
    }

    pub fn profiles(&self) -> &Profiles {
        &self.profiles
    }

    /// [`require_profile`]. The new name of an unfinished rename is refused
    /// with the command that finishes it, since `profiles add` is not what it
    /// needs.
    pub fn require(&self, given: Option<&str>) -> Result<ProfileName, CliError> {
        if let Some(name) = given.and_then(|g| ProfileName::parse(g).ok()) {
            if !self.profiles.contains(&name) {
                if let Some(p @ Pending::Rename { .. }) = self.state.pending(&name) {
                    return Err(p.refusal(&self.bin));
                }
            }
        }
        require_profile(given, &self.profiles, &self.bin, self.earlier)
    }
}

/// Where a command reads records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordsSource {
    /// Signed in as this configured profile.
    Login(ProfileName),
    /// The files downloaded into this folder.
    Files(PathBuf),
}

/// The one source a command that reads records was given (`DESIGN.md` §1.1).
/// Both flags is exit 2. Neither is exit 2 naming `--files <DIR>` as well as
/// the configured profiles. Nothing stands in for either flag.
///
/// Call it before any keychain or network work.
pub fn require_source<H>(
    flags: &SourceFlags<H>,
    configured: &Configured,
) -> Result<RecordsSource, CliError> {
    let profile = flags.profile.as_deref();
    match (profile, &flags.files) {
        (Some(_), Some(_)) => Err(CliError::Usage(
            "--profile reads a login's records and --files the files downloaded into a folder; \
             give one"
                .into(),
        )),
        (None, Some(dir)) => Ok(RecordsSource::Files(dir.clone())),
        (given, None) => configured
            .require(given)
            .map(RecordsSource::Login)
            .map_err(|e| {
                if given.is_some_and(|g| !g.is_empty()) {
                    return e;
                }
                let both = CliError::Usage(format!(
                    "{}; or pass `--files <DIR>` to read downloaded files",
                    e.message()
                ));
                match e.remedy() {
                    Some(remedy) => both.with_remedy(remedy.to_string()),
                    None => both,
                }
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    struct Help;
    impl FlagHelp for Help {
        const PROFILE: &'static str = "It is the member site's login.";
        const FILES: &'static str = "They are the statements.";
        const FILES_ALIAS: Option<&'static str> = Some("dir");
    }

    #[derive(Parser, Debug)]
    struct Both {
        #[command(flatten)]
        source: SourceFlags<Help>,
        #[command(subcommand)]
        command: Sub,
    }

    #[derive(Parser, Debug)]
    struct LoginOnly {
        #[command(flatten)]
        profile: ProfileFlag,
        #[command(subcommand)]
        command: Sub,
    }

    #[derive(clap::Subcommand, Debug)]
    enum Sub {
        Claims,
    }

    fn configured(config: serde_json::Value) -> Configured {
        let Recorded { profiles, state } = Recorded::of(config.as_object().unwrap()).unwrap();
        Configured {
            bin: "uhc".into(),
            earlier: EarlierSignIns::Never,
            profiles,
            state,
        }
    }

    fn two() -> Configured {
        configured(json!({ "profiles": { "adult1": {}, "adult2": {} } }))
    }

    fn source(args: &[&str]) -> Result<RecordsSource, CliError> {
        let flags = Both::try_parse_from([&["uhc"], args].concat()).unwrap();
        let Sub::Claims = flags.command;
        require_source(&flags.source, &two())
    }

    #[test]
    fn the_source_is_the_flag_given_before_or_after_the_command() {
        let login = RecordsSource::Login(ProfileName::parse("adult1").unwrap());
        let files = RecordsSource::Files("statements".into());
        for (args, want) in [
            (["--profile", "adult1", "claims"], &login),
            (["claims", "--profile", "adult1"], &login),
            (["claims", "--files", "statements"], &files),
            (["--dir", "statements", "claims"], &files),
        ] {
            assert_eq!(&source(&args).unwrap(), want, "{args:?}");
        }
        let one = LoginOnly::try_parse_from(["kp", "claims", "--profile", "adult2"]).unwrap();
        let Sub::Claims = one.command;
        assert_eq!(one.profile.profile.as_deref(), Some("adult2"));
        assert_eq!(one.profile.refuse("kp", "info").unwrap_err().exit_code(), 2);
    }

    #[test]
    fn neither_flag_names_both_ways_to_run_it() {
        for args in [&["claims"][..], &["claims", "--profile="]] {
            let e = source(args).unwrap_err();
            assert_eq!(e.exit_code(), 2);
            for want in ["--profile <NAME>", "--files <DIR>", "adult1, adult2"] {
                assert!(e.message().contains(want), "{want}: {e}");
            }
        }
        let e = source(&["claims", "--profile", "adult1", "--files", "x"]).unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert!(e.message().contains("give one"), "{e}");
        // An unknown name is its own error.
        let e = source(&["claims", "--profile", "adult3"]).unwrap_err();
        assert!(!e.to_string().contains("--files"), "{e}");
    }

    #[test]
    fn a_command_with_one_source_refuses_the_other() {
        let flags = |profile: Option<&str>, files: Option<&str>| {
            SourceFlags::<NoHelp>::new(profile.map(Into::into), files.map(Into::into))
        };
        let both = flags(Some("adult1"), Some("x"));
        assert_eq!(both.login(&two()).unwrap_err().exit_code(), 2);
        assert_eq!(both.files("uhc", "check", "x").unwrap_err().exit_code(), 2);
        let none = flags(None, None);
        let e = none.files("uhc", "check", "statements").unwrap_err();
        assert!(
            e.message()
                .contains("--files <DIR>`: the folder of statements"),
            "{e}"
        );
        let login = flags(Some("adult1"), None).login(&two()).unwrap();
        assert_eq!(login.as_str(), "adult1");
    }

    /// The new name is not configured yet, and `profiles add` would be the
    /// wrong way on.
    #[test]
    fn the_new_name_of_an_unfinished_rename_names_the_rename() {
        let at = configured(json!({
            "profiles": { "adult1": {} },
            "profile_state": { "renaming": { "adult1": "adult3" } },
        }));
        let e = at.require(Some("adult3")).unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert!(
            e.to_string().contains("uhc profiles rename adult1 adult3"),
            "{e}"
        );
        assert!(!e.to_string().contains("profiles add"), "{e}");
        at.require(Some("adult1")).unwrap();
        let e = at.require(Some("adult4")).unwrap_err();
        assert!(e.to_string().contains("uhc profiles add adult4"), "{e}");
    }

    #[test]
    fn the_help_says_who_takes_each_flag_and_how_a_profile_signs_in() {
        fn help<C: clap::CommandFactory>(flag: &str) -> String {
            let cmd = C::command();
            let arg = cmd.get_arguments().find(|a| a.get_long() == Some(flag));
            arg.unwrap().get_help().unwrap().to_string()
        }
        let profile = help::<Both>("profile");
        for want in [
            "takes this or --files",
            "`profiles add <NAME>`",
            "`auth login --profile <NAME>`",
            Help::PROFILE,
        ] {
            assert!(profile.contains(want), "{want}: {profile}");
        }
        assert!(help::<Both>("files").ends_with(Help::FILES));
        // A CLI without --files does not name it.
        assert!(!help::<LoginOnly>("profile").contains("--files"));
    }
}
