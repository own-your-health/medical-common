//! The tests a CLI runs over its command table
//! (`pk_med_records::test_util::commands`), over a CLI made with this crate,
//! and over one that breaks the rule they hold it to.
//!
//! This program is both: the tests run it again, and with the variable they
//! set for every CLI it is the CLI. So it has no harness.

use std::ffi::OsString;
use std::panic::{catch_unwind, AssertUnwindSafe};

use clap::{CommandFactory, Parser, Subcommand};
use pk_cli_auth::vault::{MemoryKeys, Vault};
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_config::ConfigStore;
use pk_cli_core::{output, CliError, CommonArgs};
use pk_med_records::logins::profiles::{self, Forgotten, ProfilesCmd, ProfilesHost};
use pk_med_records::logins::{Claim, Logins};
use pk_med_records::test_util::commands::{
    Commands,
    Needs::{Files, Login, Nothing, Records},
    Row,
};
use pk_med_records::test_util::logins::TempLogins;
use pk_med_records::{
    require_source, Configured, EarlierSignIns, FlagHelp, ProfileState, SourceFlags,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

struct Help;
impl FlagHelp for Help {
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
    Logout,
}

/// The shared commands and one of the CLI's own, as athena has.
#[derive(Subcommand)]
enum MyProfilesCmd {
    #[command(flatten)]
    Shared(ProfilesCmd),
    Migrate {
        name: String,
    },
}

const TABLE: &[Row] = &[
    ("auth login", &[], Login),
    ("auth status", &[], Login),
    ("auth logout", &[], Login),
    ("claims", &[], Records),
    ("check", &[], Files),
    ("profiles list", &[], Nothing),
    ("profiles add", &["adult9"], Nothing),
    ("profiles rename", &["adult1", "adult9"], Nothing),
    ("profiles remove", &["adult1"], Nothing),
    ("profiles migrate", &["adult1"], Nothing),
    ("self-update", &["--check"], Nothing),
];

#[derive(Default, Serialize, Deserialize)]
struct Config {
    #[serde(default)]
    profiles: Profiles,
    #[serde(default, skip_serializing_if = "ProfileState::is_empty")]
    profile_state: ProfileState,
}

struct Host;
impl ProfilesHost for Host {
    fn account(&self) -> &str {
        "member account"
    }
    fn sign_in(&self, name: &ProfileName) -> Option<String> {
        Some(format!("auth login --profile {name}"))
    }
    fn forget(&self, _: &Logins<'_>, _: &Claim) -> Result<Forgotten, CliError> {
        Ok(Forgotten::default())
    }
}

fn cli(mut cli: Cli, bin: &str, leaky: bool) -> Result<(), CliError> {
    let home = std::env::var("HOME").unwrap();
    let vault = Vault::new(MemoryKeys::new(), format!("{home}/.config/{bin}/vault"));
    let store = ConfigStore::new(bin);
    let logins = Logins::new::<Config>(bin, &store, Some(&vault))?;
    let configured = Configured::load(bin, &store, EarlierSignIns::Never)?;
    if leaky && cli.source.profile.is_none() {
        cli.source.profile = std::env::var("LEAKY_PROFILE").ok();
    }
    match &cli.command {
        Command::Auth(cmd) => {
            let profile = cli.source.login(&configured)?;
            let entry = format!("{profile}/session");
            match cmd {
                AuthCmd::Login => {
                    let claim = logins.before_sign_in(&profile)?;
                    logins.store(&claim, || {
                        vault.put(&entry, &pk_cli_secrets::Secret::new("dummy"))
                    })
                }
                AuthCmd::Status => vault.get(&entry).map(drop),
                AuthCmd::Logout => {
                    let claim = logins.claim(&profile)?;
                    logins.forget(&claim, || vault.delete(&entry)).map(drop)
                }
            }
        }
        Command::Profiles(cmd) => {
            cli.source.refuse(bin, "profiles")?;
            match cmd {
                MyProfilesCmd::Shared(cmd) => profiles::run(cmd, &logins, &Host, &cli.common),
                MyProfilesCmd::Migrate { name } => ProfileName::parse(name).map(drop),
            }
        }
        Command::Claims => require_source(&cli.source, &configured).map(drop),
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
    Commands::new(std::env::current_exe().unwrap(), tree, TABLE).old_files_variable("OLD_FOLDER")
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
    ("an_unfinished_rename_is_finished_first", |c| {
        c.an_unfinished_rename_is_finished_first()
    }),
    ("the_traps_work", |c| c.the_traps_work()),
];

fn main() {
    for (bin, variable) in [("good", "GOOD_CHROME"), ("leaky", "LEAKY_CHROME")] {
        if std::env::var_os(variable).is_some() {
            let args: Vec<OsString> = std::env::args_os().collect();
            let parsed = Cli::parse_from(args);
            let json = parsed.common.json;
            std::process::exit(match cli(parsed, bin, bin == "leaky") {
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
    the_profiles_commands_print_their_documents();
    println!("test the_profiles_commands_print_their_documents ... ok");
    fails("a variable is read", || {
        commands("leaky").a_command_without_its_source_is_exit_2_before_any_work()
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

/// The schemas, the streams and the exit codes of `profiles …`.
fn the_profiles_commands_print_their_documents() {
    let at = TempLogins::new("good", &[]);
    let run = |args: &[&str]| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(args)
            .env("GOOD_CHROME", "none")
            .env("HOME", at.dir())
            .env("XDG_CONFIG_HOME", at.dir().join(".config"))
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            out.status.code().unwrap(),
            text(&out.stdout),
            text(&out.stderr),
        )
    };
    let json = |args: &[&str]| {
        let (code, out, err) = run(&[args, &["--json"]].concat());
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}");
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let nothing = String::new();

    let (code, out, err) = run(&["profiles", "list"]);
    assert_eq!((code, &out), (0, &nothing));
    assert_eq!(
        err,
        "no profiles: `good profiles add <NAME>`, one per member account\n"
    );
    for (name, added) in [("adult2", true), ("adult1", true), ("adult1", false)] {
        assert_eq!(
            json(&["profiles", "add", name]),
            json!({ "schema": "profile-add/v1", "profile": name, "added": added })
        );
    }
    assert_eq!(
        json(&["profiles", "list"]),
        json!({
            "schema": "profile-list/v1",
            "profiles": [{ "name": "adult1" }, { "name": "adult2" }],
        })
    );
    assert_eq!(
        run(&["profiles", "ls"]),
        (0, "adult1\nadult2\n".into(), nothing.clone())
    );
    assert_eq!(
        json(&["profiles", "rename", "adult2", "adult3"]),
        json!({
            "schema": "profile-change/v1",
            "action": "renamed",
            "name": "adult3",
            "from": "adult2",
        })
    );
    assert_eq!(
        json(&["profiles", "remove", "adult3", "--force"]),
        json!({ "schema": "profile-remove/v1", "profile": "adult3" })
    );
    let (_, out, err) = run(&["profiles", "add", "adult3"]);
    assert_eq!(out, nothing);
    assert_eq!(
        err,
        "added profile adult3; sign in with `good auth login --profile adult3`\n"
    );
    let quiet = run(&["profiles", "remove", "adult3", "--force", "--quiet"]);
    assert_eq!(quiet, (0, nothing.clone(), nothing));
    for (args, code) in [
        (&["profiles", "add", "Adult One"][..], 2),
        (&["profiles", "rename", "adult3", "adult4"], 2),
        (&["profiles", "remove", "adult3", "--force"], 4),
        (&["profiles", "remove", "adult1"], 6),
    ] {
        assert_eq!(run(args).0, code, "{args:?}");
    }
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
