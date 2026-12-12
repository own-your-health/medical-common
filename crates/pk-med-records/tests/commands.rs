//! The tests a CLI runs over its command table
//! (`pk_med_records::test_util::commands`), over a CLI made with this crate,
//! and over two that break what they hold it to.
//!
//! This program is all three: the tests run it again, and with the variable they
//! set for every CLI it is the CLI. So it has no harness.

use std::ffi::OsString;
use std::panic::{catch_unwind, AssertUnwindSafe};

use clap::{CommandFactory, Parser, Subcommand};
use pk_cli_config::profile::command::{
    run_without_adopt, update_in, Change, ProfileHost, ProfilesWithoutAdopt,
};
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_config::ConfigStore;
use pk_cli_core::{output, CliError, CommonArgs};
use pk_med_records::test_util::commands::{
    Commands,
    Needs::{Files, Login, Nothing, Records},
    Row,
};
use pk_med_records::{refuse_profile, require_source, EarlierSignIns, SourceFlags, SourceHelp};
use serde::{Deserialize, Serialize};

struct Help;
impl SourceHelp for Help {
    const FILES: &'static str = "They are the statements from example.test.";
    const FILES_ALIAS: Option<&'static str> = Some("dir");
}

#[derive(Parser)]
#[command(name = "good")]
struct Cli {
    #[command(flatten)]
    common: CommonArgs,
    #[command(flatten)]
    source: SourceFlags<Help>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(subcommand)]
    Auth(AuthCmd),
    #[command(subcommand)]
    Profiles(MyProfilesCmd),
    #[command(subcommand)]
    Config(ConfigCmd),
    Claims,
    Check,
    SelfUpdate {
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand)]
enum AuthCmd {
    Login,
    Status,
}

#[derive(Subcommand)]
enum ConfigCmd {
    Set { note: String },
    Unset { key: String },
}

/// The shared commands and one of the CLI's own, as athena has.
#[derive(Subcommand)]
enum MyProfilesCmd {
    #[command(flatten)]
    Shared(ProfilesWithoutAdopt),
    Migrate {
        name: String,
    },
}

const TABLE: &[Row] = &[
    ("auth login", &[], Login),
    ("auth status", &[], Login),
    ("claims", &[], Records),
    ("check", &[], Files),
    ("config set", &["x"], Nothing),
    ("config unset", &["x"], Nothing),
    ("profiles list", &[], Nothing),
    ("profiles add", &["adult9"], Nothing),
    ("profiles rename", &["adult1", "adult9"], Nothing),
    ("profiles remove", &["adult1"], Nothing),
    ("profiles leftovers", &[], Nothing),
    ("profiles migrate", &["adult1"], Nothing),
    ("self-update", &["--check"], Nothing),
];

#[derive(Default, Serialize, Deserialize)]
struct Config {
    #[serde(default)]
    note: String,
    #[serde(default)]
    profiles: Profiles,
}

struct Host(ConfigStore);
impl ProfileHost for Host {
    type Help = SourceFlags<Help>;
    fn bin(&self) -> &str {
        "good"
    }
    fn load(&self) -> Result<Profiles, CliError> {
        Ok(self.0.load::<Config>()?.profiles)
    }
    fn save(&self, _: &Profiles) -> Result<(), CliError> {
        unreachable!("`update` writes the config")
    }
    fn update(&self, change: Change<'_>) -> Result<(), CliError> {
        update_in(&self.0, |config: &mut Config| &mut config.profiles, change)
    }
    fn leftovers(&self, _: &LeftoversArgs, _: &mut Leftovers) -> Result<(), CliError> {
        Ok(())
    }
    fn remove_leftover(&self, _: &Leftover) -> Result<(), CliError> {
        Ok(())
    }
}

/// What a CLI can get wrong, by the name it runs under.
const LEAKY: &str = "leaky";
const RAW: &str = "raw";

fn cli(mut cli: Cli, bin: &str) -> Result<(), CliError> {
    let host = Host(ConfigStore::new(bin));
    let profiles = host.load()?;
    if bin == LEAKY && cli.source.profile.is_none() {
        cli.source.profile = std::env::var("LEAKY_PROFILE").ok();
    }
    let never = EarlierSignIns::Never;
    match &cli.command {
        Command::Auth(_) => {
            cli.source.login(&profiles, bin, never)?;
            let vault = host.0.path()?.with_file_name("vault");
            std::fs::read_dir(&vault)
                .map(drop)
                .map_err(|e| CliError::Other(format!("reading {}: {e}", vault.display())))
        }
        Command::Profiles(cmd) => {
            cli.source.refuse(bin, "profiles")?;
            match cmd {
                MyProfilesCmd::Shared(cmd) => run_without_adopt(cmd, &host, &cli.common),
                MyProfilesCmd::Migrate { name } => ProfileName::parse(name).map(drop),
            }
        }
        Command::Config(ConfigCmd::Set { note }) => {
            if bin == LEAKY {
                refuse_profile(cli.source.profile.as_deref(), bin, "config set")?;
            } else {
                cli.source.refuse(bin, "config set")?;
            }
            if bin == RAW {
                let mut config: Config = host.0.load()?;
                config.note = note.clone();
                let text = serde_json::to_string(&config).unwrap();
                std::fs::write(host.0.path()?, text).unwrap();
                return Ok(());
            }
            host.0.update(|config: &mut Config| {
                config.note = note.clone();
                Ok(())
            })
        }
        Command::Config(ConfigCmd::Unset { key }) => {
            cli.source.refuse(bin, "config unset")?;
            Err(CliError::Usage(format!("no key `{key}`")))
        }
        Command::Claims => require_source(&cli.source, &profiles, bin, never).map(drop),
        Command::Check => cli.source.files(bin, "check", "statements").map(drop),
        Command::SelfUpdate { .. } => {
            cli.source.refuse(bin, "self-update")?;
            let proxy = std::env::var("HTTPS_PROXY").unwrap();
            std::net::TcpStream::connect(proxy.trim_start_matches("http://")).unwrap();
            Err(CliError::Upstream("hung up".into()))
        }
    }
}

fn commands(bin: &'static str) -> Commands {
    let tree = Cli::command().name(bin);
    table(tree, TABLE).failing_config("config unset", "no key `x`")
}

fn table(tree: clap::Command, rows: &'static [Row]) -> Commands {
    Commands::new(std::env::current_exe().unwrap(), tree, rows).old_files_variable("OLD_FOLDER")
}

type Test = (&'static str, fn(&Commands));

const TESTS: &[Test] = &[
    ("every_command_is_in_the_table", |c| {
        c.every_command_is_in_the_table()
    }),
    ("no_flag_is_filled_from_the_environment", |c| {
        c.no_flag_is_filled_from_the_environment()
    }),
    (
        "a_command_without_its_source_is_exit_2_before_any_work",
        |c| c.a_command_without_its_source_is_exit_2_before_any_work(),
    ),
    ("a_source_the_command_does_not_take_is_exit_2", |c| {
        c.a_source_the_command_does_not_take_is_exit_2()
    }),
    ("the_other_commands_run_without_a_profile", |c| {
        c.the_other_commands_run_without_a_profile()
    }),
    ("with_no_profile_the_error_says_how_to_add_one", |c| {
        c.with_no_profile_the_error_says_how_to_add_one()
    }),
    (
        "an_older_release_refuses_a_config_with_a_new_profile",
        |c| c.an_older_release_refuses_a_config_with_a_new_profile(),
    ),
    ("the_traps_work", |c| c.the_traps_work()),
];

fn main() {
    for (bin, variable) in [
        ("good", "GOOD_CHROME"),
        (LEAKY, "LEAKY_CHROME"),
        (RAW, "RAW_CHROME"),
    ] {
        if std::env::var_os(variable).is_some() {
            let args: Vec<OsString> = std::env::args_os().collect();
            let parsed = Cli::parse_from(args);
            let json = parsed.common.json;
            std::process::exit(match cli(parsed, bin) {
                Ok(()) => 0,
                Err(e) => output::fail(&e, json),
            });
        }
    }
    let good = commands("good");
    for (name, test) in TESTS {
        test(&good);
        println!("test {name} ... ok");
    }
    fails("a variable is read", || {
        commands(LEAKY).a_command_without_its_source_is_exit_2_before_any_work()
    });
    fails("a command ignores --files", || {
        commands(LEAKY).a_source_the_command_does_not_take_is_exit_2()
    });
    fails("a config command fails", || {
        table(Cli::command(), TABLE).an_older_release_refuses_a_config_with_a_new_profile()
    });
    fails("a config command fails for another reason", || {
        table(Cli::command(), TABLE)
            .failing_config("config unset", "locked")
            .an_older_release_refuses_a_config_with_a_new_profile()
    });
    fails("a config command does not parse", || {
        table(Cli::command(), &[("config unset", &[], Nothing)])
            .failing_config("config unset", "")
            .an_older_release_refuses_a_config_with_a_new_profile()
    });
    fails("the config is written without ConfigStore", || {
        commands(RAW).an_older_release_refuses_a_config_with_a_new_profile()
    });
    fails("a flag reads a variable", || {
        let tree = Cli::command().mut_arg("profile", |a| a.env("GOOD_PROFILE"));
        Commands::new("good", tree, TABLE).no_flag_is_filled_from_the_environment()
    });
    fails("a command is not in the table", || {
        let tree = Cli::command().subcommand(clap::Command::new("new"));
        Commands::new("good", tree, TABLE).every_command_is_in_the_table()
    });
}

/// `test` must fail.
fn fails(what: &str, test: impl FnOnce()) {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let failed = catch_unwind(AssertUnwindSafe(test)).is_err();
    std::panic::set_hook(hook);
    assert!(failed, "passed although {what}");
    println!("test fails when {what} ... ok");
}
