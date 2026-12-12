//! The tests every CLI runs over its command table: each command names its
//! source, and nothing picks one (`DESIGN.md` §1.1).
//!
//! A CLI's whole test file:
//!
//! ```ignore
//! use clap::CommandFactory;
//! use pk_med_records::test_util::commands::{Commands, Needs::*};
//!
//! fn commands() -> Commands {
//!     Commands::new(
//!         env!("CARGO_BIN_EXE_uhc"),
//!         uhc::cli::Cli::command(),
//!         &[
//!             ("auth login", &["--browser"], Login),
//!             ("claims list", &[], Records),
//!             ("info", &[], Nothing),
//!             // …every command, with the arguments that leave only its
//!             // source missing.
//!         ],
//!     )
//! }
//!
//! pk_med_records::command_tests!(commands());
//! ```
//!
//! Each test runs the binary in a home of its own with two traps set. The
//! vault's folder is a plain file, so a look at a stored sign-in fails with
//! exit 1, and the proxy variables name a listener of the test's, where any
//! request arrives. `<PREFIX>_KEYCHAIN_SERVICE` names a service that holds
//! nothing. [`Commands::the_traps_work`] shows that both traps spring.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pk_cli_config::profile::{NEWER_KEY, STORAGE_KEY};
use serde_json::{json, Value};
use Needs::{Files, Login, Nothing, Records};

/// What a command must be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// `--profile <NAME>`, and it refuses `--files`.
    Login,
    /// `--profile <NAME>`, or `--files <DIR>` in a CLI that has that flag.
    Records,
    /// `--files <DIR>`, and it refuses `--profile`.
    Files,
    /// Neither, and it refuses both: it uses no sign-in and reads no records.
    Nothing,
}

/// A command's path, the arguments that leave only its source missing, and
/// what it needs.
pub type Row = (&'static str, &'static [&'static str], Needs);

/// A CLI and its command table.
pub struct Commands {
    exe: PathBuf,
    tree: clap::Command,
    rows: &'static [Row],
    old_files_variables: Vec<&'static str>,
    old_files_keys: Vec<&'static str>,
    reads_a_sign_in: &'static [&'static str],
    makes_a_request: &'static [&'static str],
    failing_config: Vec<(&'static str, &'static str)>,
}

/// The tests of a CLI's [`Commands`](crate::test_util::commands::Commands),
/// each a `#[test]`.
#[macro_export]
macro_rules! command_tests {
    ($commands:expr) => {
        $crate::command_tests!(@ $commands;
            every_command_is_in_the_table
            no_flag_is_filled_from_the_environment
            a_command_without_its_source_is_exit_2_before_any_work
            a_source_the_command_does_not_take_is_exit_2
            the_other_commands_run_without_a_profile
            with_no_profile_the_error_says_how_to_add_one
            an_older_release_refuses_a_config_with_a_new_profile
            the_traps_work
        );
    };
    (@ $commands:expr; $($name:ident)*) => {
        $(#[test] fn $name() { $commands.$name(); })*
    };
}

impl Commands {
    /// `exe` is the binary (`env!("CARGO_BIN_EXE_<bin>")`) and `tree` its
    /// clap command, whose name is the binary's.
    pub fn new(exe: impl Into<PathBuf>, tree: clap::Command, rows: &'static [Row]) -> Self {
        Commands {
            exe: exe.into(),
            tree,
            rows,
            old_files_variables: Vec::new(),
            old_files_keys: Vec::new(),
            reads_a_sign_in: &["auth", "status", "--profile", "adult1"],
            makes_a_request: &["self-update", "--check"],
            failing_config: Vec::new(),
        }
    }

    /// A variable an earlier release read a folder from. `<PREFIX>_PROFILE`
    /// and `<PREFIX>_FILES` are always tried.
    pub fn old_files_variable(mut self, name: &'static str) -> Self {
        self.old_files_variables.push(name);
        self
    }

    /// A config key an earlier release read a folder from.
    pub fn old_files_key(mut self, key: &'static str) -> Self {
        self.old_files_keys.push(key);
        self
    }

    /// A command that looks at `adult1`'s stored sign-in, when it is not
    /// `auth status --profile adult1`.
    pub fn reads_a_sign_in(mut self, line: &'static [&'static str]) -> Self {
        self.reads_a_sign_in = line;
        self
    }

    /// A command that makes a request and needs no sign-in, when it is not
    /// `self-update --check`.
    pub fn makes_a_request(mut self, line: &'static [&'static str]) -> Self {
        self.makes_a_request = line;
        self
    }

    /// A `config` command whose row cannot succeed in an empty home (`config
    /// set` in a CLI with no key left to set), and what its error says. Every
    /// other one must succeed.
    pub fn failing_config(mut self, path: &'static str, says: &'static str) -> Self {
        self.failing_config.push((path, says));
        self
    }

    fn bin(&self) -> &str {
        self.tree.get_name()
    }

    /// The prefix of the CLI's variables: `pk_cli_auth::vault::keychain_for`'s.
    fn prefix(&self) -> String {
        self.bin().to_uppercase().replace(['-', '.', ' '], "_")
    }

    fn reads_files(&self) -> bool {
        self.tree
            .get_arguments()
            .any(|a| a.get_long() == Some("files"))
    }

    fn rows(&self, needs: &'static [Needs]) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|row| needs.contains(&row.2))
    }

    // --------------------------------------------------------- the tests

    /// The table holds every command of the tree and no other, so a new
    /// command is put in a group before it ships.
    pub fn every_command_is_in_the_table(&self) {
        let mut tree = Vec::new();
        leaves(&self.tree, "", &mut tree);
        for path in &tree {
            assert!(
                self.rows.iter().any(|row| row.0 == path),
                "`{} {path}` is not in the table: say what it needs",
                self.bin()
            );
        }
        for (path, ..) in self.rows {
            assert!(
                tree.iter().any(|t| t == path),
                "the table has `{path}`, which {} does not",
                self.bin()
            );
        }
    }

    /// No flag but `--config` takes its value from the environment, and the
    /// two that name a source have no default.
    pub fn no_flag_is_filled_from_the_environment(&self) {
        fn check(cmd: &clap::Command) {
            for arg in cmd.get_arguments() {
                let name = arg.get_id();
                assert!(
                    arg.get_env().is_none() || arg.get_long() == Some("config"),
                    "{}: {name} reads a variable",
                    cmd.get_name()
                );
                if matches!(arg.get_long(), Some("profile" | "files")) {
                    assert!(arg.get_default_values().is_empty(), "{name} has a default");
                }
            }
            cmd.get_subcommands().for_each(check);
        }
        check(&self.tree);
    }

    /// Each command that needs a source, with the flag missing, empty,
    /// unknown, and only in the variables and the config keys earlier
    /// releases read, with one and with two profiles: exit 2 naming what is
    /// missing, nothing on stdout, no sign-in read and no request.
    pub fn a_command_without_its_source_is_exit_2_before_any_work(&self) {
        let both = self.reads_files();
        for names in [&["adult1"][..], &["adult1", "adult2"]] {
            let sandbox = Sandbox::new(self, names);
            let records = sandbox.records();
            let prefix = self.prefix();
            let mut old = vec![
                (format!("{prefix}_PROFILE"), "adult1"),
                (format!("{prefix}_FILES"), records.as_str()),
            ];
            let more = self.old_files_variables.iter();
            old.extend(more.map(|v| (v.to_string(), records.as_str())));
            for (path, args, needs) in self.rows(&[Login, Records, Files]) {
                let bare = line(path, args, &[]);
                let mut runs = vec![bare.clone()];
                if *needs != Files {
                    runs.push(line(path, args, &["--profile="]));
                    runs.push(line(path, args, &["--profile", "adult3"]));
                }
                if both && *needs != Login {
                    runs.push(line(path, args, &["--files="]));
                }
                for run in runs {
                    // Alone, with every old variable, and with each.
                    let each = old.iter().map(std::slice::from_ref);
                    for variables in [&[][..], &old].into_iter().chain(each) {
                        let out = sandbox.run(&run, variables);
                        let text = stderr(&out);
                        let case =
                            format!("{run:?} with {variables:?}, {names:?} configured: {text}");
                        assert_eq!(out.status.code(), Some(2), "{case}");
                        assert!(out.stdout.is_empty(), "{case}");
                        if run.last() == Some(&"--files=") {
                            assert!(text.contains("--files"), "{case}");
                        } else if *needs != Files {
                            assert!(text.contains(&names.join(", ")), "{case}");
                        }
                        if *needs == Files || (both && *needs == Records && run == bare) {
                            assert!(text.contains("--files <DIR>"), "{case}");
                        }
                        assert!(!sandbox.requested(), "{case}");
                    }
                }
            }
        }
    }

    /// One source at a time, and only the kind the command takes.
    pub fn a_source_the_command_does_not_take_is_exit_2(&self) {
        let sandbox = Sandbox::new(self, &["adult1"]);
        let records = sandbox.records();
        let both = ["--profile", "adult1", "--files", &records];
        let (profile, files) = both.split_at(2);
        for (path, args, needs) in self.rows {
            // The flags given, and the one the error names.
            let cases = match needs {
                Nothing => vec![(profile, "--profile"), (files, "--files")],
                Files => vec![(&both[..], "--profile")],
                Login | Records => vec![(&both[..], "--files")],
            };
            for (flags, refused) in cases {
                if flags.contains(&"--files") && !self.reads_files() {
                    continue;
                }
                let run = line(path, args, flags);
                let out = sandbox.run(&run, &[]);
                let text = stderr(&out);
                assert_eq!(out.status.code(), Some(2), "{run:?}: {text}");
                assert!(text.contains(refused), "{run:?}: {text}");
                assert!(!sandbox.requested(), "{run:?}");
            }
        }
    }

    /// A command that needs neither flag never asks for one.
    pub fn the_other_commands_run_without_a_profile(&self) {
        for (path, args, _) in self.rows(&[Nothing]) {
            let run = line(path, args, &[]);
            // It would wait on the listener. `the_traps_work` answers it.
            if run == self.makes_a_request {
                continue;
            }
            let text = stderr(&Sandbox::new(self, &["adult1"]).run(&run, &[]));
            assert!(!text.contains("--profile <NAME>`;"), "{run:?}: {text}");
        }
    }

    /// With no profile at all the error says how to add one, and names no
    /// command the CLI lacks.
    pub fn with_no_profile_the_error_says_how_to_add_one(&self) {
        let sandbox = Sandbox::new(self, &[]);
        let add = format!("{} profiles add <NAME>", self.bin());
        for (path, args, _) in self.rows(&[Login, Records]) {
            let run = line(path, args, &[]);
            let out = sandbox.run(&run, &[]);
            let text = stderr(&out);
            assert_eq!(out.status.code(), Some(2), "{run:?}: {text}");
            assert!(text.contains(&add), "{run:?}: {text}");
            assert!(!text.contains("adopt"), "{run:?}: {text}");
        }
    }

    /// A new profile records the storage name that what it keeps is under,
    /// which a release from before storage names would not read. The config
    /// file then holds the key that stops one (`NEWER_KEY`), after `profiles
    /// add` and `rename` and after each `config` command of the table. Only
    /// `ConfigStore` writes that key: this fails for a CLI that writes the
    /// file itself. A `config` command that failed may have written nothing,
    /// so each must succeed, or fail as [`failing_config`](Self::failing_config)
    /// says.
    pub fn an_older_release_refuses_a_config_with_a_new_profile(&self) {
        let sandbox = Sandbox::new(self, &[]);
        let change = |run: &[&str]| {
            let out = sandbox.run(run, &[]);
            assert!(out.status.success(), "{run:?}: {}", stderr(&out));
        };
        let stored = |name: &str, run: &[&str]| {
            let profiles = sandbox.config()["profiles"].take();
            assert!(
                profiles.get(NEWER_KEY).is_some(),
                "after {run:?} an older release would read the config: write it with \
                 `ConfigStore::update`"
            );
            profiles[name][STORAGE_KEY].clone()
        };
        let add = ["profiles", "add", "adult1"];
        change(&add);
        let storage = stored("adult1", &add);
        assert!(storage.is_string(), "{storage}");
        let mut name = "adult1";
        if self.rows.iter().any(|row| row.0 == "profiles rename") {
            let rename = ["profiles", "rename", "adult1", "adult8"];
            change(&rename);
            name = "adult8";
            assert_eq!(stored(name, &rename), storage, "after {rename:?}");
        }
        for (path, args, _) in self.rows.iter().filter(|r| r.0.starts_with("config ")) {
            let run = line(path, args, &[]);
            // clap's error is exit 2, as the CLI's own are.
            let words = std::iter::once(self.bin()).chain(run.iter().copied());
            if let Err(e) = self.tree.clone().try_get_matches_from(words) {
                panic!("{run:?} does not parse, so its row tests nothing: {e}");
            }
            let out = sandbox.run(&run, &[]);
            let text = stderr(&out);
            match self.failing_config.iter().find(|(p, _)| p == path) {
                Some((_, says)) => assert!(
                    !out.status.success() && text.contains(says),
                    "{run:?} should fail with `{says}`: {} {text}",
                    out.status
                ),
                None => assert!(out.status.success(), "{run:?}: {text}"),
            }
            assert_eq!(stored(name, &run), storage, "after {run:?}");
        }
    }

    /// A command that does reach a stored sign-in, or the network, is
    /// caught.
    pub fn the_traps_work(&self) {
        let sandbox = Sandbox::new(self, &["adult1"]);
        let out = sandbox.run(self.reads_a_sign_in, &[]);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(stderr(&out).contains("vault"), "{}", stderr(&out));
        assert!(!sandbox.requested());

        // Hangs up on whatever arrives, so the command ends.
        let proxy = sandbox.proxy.try_clone().unwrap();
        proxy.set_nonblocking(false).unwrap();
        let (arrived, arrival) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = arrived.send(proxy.accept().is_ok());
        });
        let out = sandbox.run(self.makes_a_request, &[]);
        assert!(
            !out.status.success(),
            "it reached the network past the trap"
        );
        assert_eq!(
            arrival.recv_timeout(Duration::from_secs(10)),
            Ok(true),
            "no request arrived: {}",
            stderr(&out)
        );
    }
}

/// The path of every command that has no subcommands of its own.
fn leaves(cmd: &clap::Command, path: &str, found: &mut Vec<String>) {
    for sub in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
        let path = format!("{path} {}", sub.get_name()).trim().to_string();
        if sub.has_subcommands() {
            leaves(sub, &path, found);
        } else {
            found.push(path);
        }
    }
}

/// The command's path and its own arguments, then `flags`.
fn line<'a>(path: &'a str, args: &[&'a str], flags: &[&'a str]) -> Vec<&'a str> {
    path.split(' ')
        .chain(args.iter().chain(flags).copied())
        .collect()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A home of the test's own, with both traps set.
struct Sandbox<'a> {
    cli: &'a Commands,
    dir: PathBuf,
    proxy: TcpListener,
}

impl<'a> Sandbox<'a> {
    fn new(cli: &'a Commands, profiles: &[&str]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "{}-commands-{}-{}",
            cli.bin(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = dir.join(".config").join(cli.bin());
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir(dir.join("records")).unwrap();
        let mut json = json!({ "profiles": {} });
        for name in profiles {
            json["profiles"][name] = json!({});
        }
        for key in &cli.old_files_keys {
            json[key] = dir.join("records").to_str().unwrap().into();
        }
        std::fs::write(config.join("config.json"), json.to_string()).unwrap();
        std::fs::write(config.join("vault"), "not a folder").unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        Sandbox { cli, dir, proxy }
    }

    /// The CLI's config file as it is now.
    fn config(&self) -> Value {
        let file = self.dir.join(".config").join(self.cli.bin());
        let text = std::fs::read_to_string(file.join("config.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn records(&self) -> String {
        self.dir.join("records").to_str().unwrap().to_string()
    }

    fn run(&self, args: &[&str], variables: &[(String, &str)]) -> Output {
        let prefix = self.cli.prefix();
        let proxy = format!("http://{}", self.proxy.local_addr().unwrap());
        Command::new(&self.cli.exe)
            .args(args)
            .current_dir(&self.dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join(".config"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env(
                format!("{prefix}_KEYCHAIN_SERVICE"),
                format!("piekstra.{}.hermetic-tests", self.cli.bin()),
            )
            .env(format!("{prefix}_CHROME"), self.dir.join("no-chrome"))
            .env("HTTP_PROXY", &proxy)
            .env("HTTPS_PROXY", &proxy)
            .envs(variables.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Whether a request arrived since the last look.
    fn requested(&self) -> bool {
        self.proxy.accept().is_ok()
    }
}

impl Drop for Sandbox<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
