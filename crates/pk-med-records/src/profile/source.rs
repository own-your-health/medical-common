//! Which source a command reads, and the flags that name it.

use std::fmt;
use std::marker::PhantomData;
use std::path::PathBuf;

use clap::{Arg, ArgMatches, Args, Command};
use pk_cli_config::profile::{DefaultHelp, FlagHelp, ProfileFlag, Profiles, StoredProfile};
use pk_cli_core::CliError;

use super::{require_profile, EarlierSignIns};

/// What [`SourceFlags`]' help says in one CLI:
///
/// ```ignore
/// pub struct Help;
/// impl SourceHelp for Help {
///     const SIGN_IN: &'static str = "auth login --browser --profile <NAME>";
///     const FILES: &'static str = "They are the EOB statement PDFs from myuhc.com.";
/// }
/// // #[command(flatten)] source: SourceFlags<Help>,
/// // impl ProfileHost for Host { type Help = SourceFlags<Help>; … }
/// ```
///
/// A CLI whose only source is a login flattens cli-common's
/// `ProfileFlag<impl FlagHelp>` instead.
pub trait SourceHelp {
    /// [`FlagHelp::SIGN_IN`]: the command that signs a profile in, with
    /// `<NAME>` where the name goes.
    const SIGN_IN: &'static str = DefaultHelp::SIGN_IN;
    /// After `--files`' help, a sentence or more.
    const FILES: &'static str = "";
    /// An older name of `--files` the CLI still takes (`dir`).
    const FILES_ALIAS: Option<&'static str> = None;
}

/// [`SourceHelp`]'s defaults.
pub struct NoHelp;
impl SourceHelp for NoHelp {}

/// The global `--profile <NAME>` and `--files <DIR>` of a CLI that reads
/// downloaded files as well as a login, flattened into its top-level
/// arguments. Neither reads a variable or has a default.
/// [`require_source`] checks them.
///
/// It is also the [`FlagHelp`] of its `--profile`, for `ProfileHost::Help`,
/// so `--help` and `profiles add` name one sign-in command.
pub struct SourceFlags<H = NoHelp> {
    pub profile: Option<String>,
    pub files: Option<PathBuf>,
    help: PhantomData<fn() -> H>,
}

impl<H: SourceHelp> FlagHelp for SourceFlags<H> {
    const ABOUT: &'static str = "The login this command signs in as, one profile per account. A \
                                 command that reads records takes this or --files; one about the \
                                 sign-in itself takes only this. There is no default.";
    const SIGN_IN: &'static str = H::SIGN_IN;
}

impl<H: SourceHelp> Args for SourceFlags<H> {
    fn augment_args(cmd: Command) -> Command {
        let files = Arg::new("files")
            .long("files")
            .global(true)
            .value_name("DIR")
            .value_parser(clap::value_parser!(PathBuf))
            .help(
                format!(
                    "Read the files downloaded into this folder, with no sign-in. A command that \
                     reads records takes this or --profile, never both. There is no default. {}",
                    H::FILES
                )
                .trim_end()
                .to_string(),
            );
        ProfileFlag::<Self>::augment_args(cmd).arg(match H::FILES_ALIAS {
            Some(alias) => files.visible_alias(alias),
            None => files,
        })
    }
    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

impl<H> clap::FromArgMatches for SourceFlags<H> {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Self::from_arg_matches_mut(&mut matches.clone())
    }
    fn from_arg_matches_mut(matches: &mut ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self::new(
            matches.remove_one("profile"),
            matches.remove_one("files"),
        ))
    }
    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        let given: Self = Self::from_arg_matches(matches)?;
        self.profile = given.profile.or(self.profile.take());
        self.files = given.files.or(self.files.take());
        Ok(())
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

impl<H> SourceFlags<H> {
    pub fn new(profile: Option<String>, files: Option<PathBuf>) -> Self {
        Self {
            profile,
            files,
            help: PhantomData,
        }
    }

    /// The profile of a command about the sign-in itself (`auth login`,
    /// `patients label`, `api`), by [`require_profile`]: `--files` is exit 2.
    pub fn login(
        &self,
        configured: &Profiles,
        bin: &str,
        earlier: EarlierSignIns,
    ) -> Result<StoredProfile, CliError> {
        if self.files.is_some() {
            return Err(CliError::Usage(
                "this command is about a sign-in and takes --profile; --files reads downloaded \
                 files and has none"
                    .into(),
            ));
        }
        require_profile(self.profile.as_deref(), configured, bin, earlier)
    }

    /// The folder of a command that reads only files (`import check`).
    /// `what` is what the owner downloads into it.
    pub fn files(&self, bin: &str, command: &str, what: &str) -> Result<PathBuf, CliError> {
        refuse_profile(self.profile.as_deref(), bin, command)?;
        self.files.clone().ok_or_else(|| {
            CliError::Usage(format!(
                "`{bin} {command}` needs `--files <DIR>`: the folder of {what}"
            ))
        })
    }

    /// For a command that takes neither source: `--profile` is exit 2
    /// ([`refuse_profile`]), and so is `--files`. `command` is its path.
    pub fn refuse(&self, bin: &str, command: &str) -> Result<(), CliError> {
        refuse_profile(self.profile.as_deref(), bin, command)?;
        match self.files {
            Some(_) => Err(CliError::Usage(format!(
                "`{bin} {command}` reads no records and takes no --files"
            ))),
            None => Ok(()),
        }
    }
}

/// For a command that uses no sign-in: `--profile` is exit 2. `command` is
/// its path (`config show`).
pub fn refuse_profile(given: Option<&str>, bin: &str, command: &str) -> Result<(), CliError> {
    match given {
        Some(_) => Err(CliError::Usage(format!(
            "`{bin} {command}` needs no sign-in and takes no --profile"
        ))),
        None => Ok(()),
    }
}

/// Where a command reads records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordsSource {
    /// Signed in as this configured profile.
    Login(StoredProfile),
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
    configured: &Profiles,
    bin: &str,
    earlier: EarlierSignIns,
) -> Result<RecordsSource, CliError> {
    let given = flags.profile.as_deref();
    match (given, &flags.files) {
        (Some(_), Some(_)) => Err(CliError::Usage(
            "--profile reads a login's records and --files the files downloaded into a folder; \
             give one"
                .into(),
        )),
        (None, Some(dir)) => Ok(RecordsSource::Files(dir.clone())),
        (given, None) => require_profile(given, configured, bin, earlier)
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
    use clap::{CommandFactory, Parser};
    use pk_cli_config::profile::ProfileName;

    const NEVER: EarlierSignIns = EarlierSignIns::Never;

    struct Help;
    impl SourceHelp for Help {
        const SIGN_IN: &'static str = "auth login --browser --profile <NAME>";
        const FILES: &'static str = "They are the statements.";
        const FILES_ALIAS: Option<&'static str> = Some("dir");
    }

    #[derive(Parser, Debug)]
    struct Cli {
        #[command(flatten)]
        source: SourceFlags<Help>,
        #[command(subcommand)]
        command: Sub,
    }

    #[derive(clap::Subcommand, Debug)]
    enum Sub {
        Claims,
    }

    fn name(name: &str) -> ProfileName {
        ProfileName::parse(name).unwrap()
    }

    fn two() -> Profiles {
        let mut profiles = Profiles::new();
        profiles.add(name("adult1"));
        profiles.add(name("adult2"));
        profiles
    }

    fn source(args: &[&str], configured: &Profiles) -> Result<RecordsSource, CliError> {
        let cli = Cli::try_parse_from([&["uhc"], args].concat()).unwrap();
        let Sub::Claims = cli.command;
        require_source(&cli.source, configured, "uhc", NEVER)
    }

    #[test]
    fn the_source_is_the_flag_given_before_or_after_the_command() {
        let configured = two();
        let login = RecordsSource::Login(configured.stored(&name("adult1")).unwrap());
        let files = RecordsSource::Files("statements".into());
        for (args, want) in [
            (["--profile", "adult1", "claims"], &login),
            (["claims", "--profile", "adult1"], &login),
            (["claims", "--files", "statements"], &files),
            (["--dir", "statements", "claims"], &files),
        ] {
            assert_eq!(&source(&args, &configured).unwrap(), want, "{args:?}");
        }
    }

    #[test]
    fn neither_flag_names_both_ways_to_run_it() {
        for args in [&["claims"][..], &["claims", "--profile="]] {
            let e = source(args, &two()).unwrap_err();
            assert_eq!(e.exit_code(), 2);
            for want in ["--profile <NAME>", "--files <DIR>", "adult1, adult2"] {
                assert!(e.message().contains(want), "{want}: {e}");
            }
        }
        let both = ["claims", "--profile", "adult1", "--files", "x"];
        let e = source(&both, &two()).unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert!(e.message().contains("give one"), "{e}");
        // An unknown name is its own error.
        let e = source(&["claims", "--profile", "adult3"], &two()).unwrap_err();
        assert!(!e.to_string().contains("--files"), "{e}");
    }

    #[test]
    fn a_command_with_one_source_refuses_the_other() {
        let flags = |profile: Option<&str>, files: Option<&str>| {
            SourceFlags::<NoHelp>::new(profile.map(Into::into), files.map(Into::into))
        };
        let login = |f: &SourceFlags| f.login(&two(), "uhc", NEVER);
        let both = flags(Some("adult1"), Some("x"));
        assert_eq!(login(&both).unwrap_err().exit_code(), 2);
        assert_eq!(both.files("uhc", "check", "x").unwrap_err().exit_code(), 2);
        for (given, named) in [
            (flags(Some("adult1"), None), "--profile"),
            (flags(None, Some("x")), "--files"),
        ] {
            let e = given.refuse("uhc", "config show").unwrap_err();
            assert_eq!(e.exit_code(), 2);
            assert!(e.message().contains(named), "{e}");
        }
        assert!(flags(None, None).refuse("uhc", "config show").is_ok());
        let folder = flags(None, Some("x")).files("uhc", "check", "x").unwrap();
        assert_eq!(folder, PathBuf::from("x"));
        let e = flags(None, None)
            .files("uhc", "check", "statements")
            .unwrap_err();
        assert!(
            e.message()
                .contains("--files <DIR>`: the folder of statements"),
            "{e}"
        );
        let got = login(&flags(Some("adult1"), None)).unwrap();
        assert_eq!(got.name().as_str(), "adult1");
    }

    /// One sign-in command, the CLI's own, in `--help` and in what
    /// `profiles add` says.
    #[test]
    fn the_help_says_who_takes_each_flag_and_how_a_profile_signs_in() {
        let cmd = Cli::command();
        let help = |flag: &str| {
            let arg = cmd.get_arguments().find(|a| a.get_long() == Some(flag));
            arg.unwrap().get_help().unwrap().to_string()
        };
        let profile = help("profile");
        for want in ["takes this or --files", "`profiles list`", Help::SIGN_IN] {
            assert!(profile.contains(want), "{want}: {profile}");
        }
        assert!(help("files").ends_with(Help::FILES));
        assert_eq!(
            SourceFlags::<Help>::sign_in(&name("adult1")),
            "auth login --browser --profile adult1"
        );
    }
}
