//! The profile or the files a command reads (`DESIGN.md` §1.1): `--profile`
//! or `--files`, and nothing else.

mod source;
pub(crate) mod state;

use pk_cli_config::profile::{self, ProfileName, Profiles};
use pk_cli_core::CliError;

pub use source::{
    require_source, Configured, FlagHelp, NoHelp, ProfileFlag, RecordsSource, SourceFlags,
};
pub use state::ProfileState;

/// Whether a CLI kept sign-ins before it had profiles, and so has
/// `profiles migrate <NAME>` to move them into one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EarlierSignIns {
    /// It has had profiles from its first release.
    Never,
    /// `profiles migrate <NAME>` moves them.
    Migrate,
}

/// The profile named by `given`, the `--profile` flag, which must be
/// configured. A missing, empty, malformed or unknown name is exit 2, as
/// cli-common's `profile::require` gives it.
///
/// With no profile configured, that function's remedy offers `profiles
/// adopt`, a command of the CLIs that had one account before profiles. A
/// `health-records/v1` CLI has no such command, so the remedy here names
/// `profiles add`, and `profiles migrate` where there is one.
///
/// Call it before any keychain or network work.
pub fn require_profile(
    given: Option<&str>,
    configured: &Profiles,
    bin: &str,
    earlier: EarlierSignIns,
) -> Result<ProfileName, CliError> {
    let given = given.filter(|g| !g.is_empty());
    let name = match given {
        // A malformed name keeps its own error, which says what a name is.
        Some(raw) => Some(ProfileName::parse(raw)?),
        None => None,
    };
    profile::require(given, configured, bin).map_err(|e| {
        if !configured.is_empty() {
            return e;
        }
        let name = name.as_ref().map_or("<NAME>", ProfileName::as_str);
        let mut remedy = format!("add one with `{bin} profiles add {name}`");
        if earlier == EarlierSignIns::Migrate {
            remedy.push_str(&format!(
                ", or, if {bin} was signed in before it had profiles, move those sign-ins into \
                 one with `{bin} profiles migrate {name}`"
            ));
        }
        e.with_remedy(remedy)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(names: &[&str]) -> Profiles {
        let mut p = Profiles::new();
        for n in names {
            assert!(p.add(ProfileName::parse(n).unwrap()));
        }
        p
    }

    fn refused(given: Option<&str>, names: &[&str], earlier: EarlierSignIns) -> (String, String) {
        let e = require_profile(given, &configured(names), "athena", earlier).unwrap_err();
        assert_eq!(e.exit_code(), 2, "{e}");
        (e.to_string(), e.remedy().unwrap_or_default().to_string())
    }

    #[test]
    fn a_configured_name_is_the_profile() {
        let got = require_profile(
            Some("adult1"),
            &configured(&["adult1", "adult2"]),
            "athena",
            EarlierSignIns::Never,
        );
        assert_eq!(got.unwrap().as_str(), "adult1");
    }

    #[test]
    fn a_missing_name_lists_the_profiles_and_a_lone_one_is_not_picked() {
        for given in [None, Some("")] {
            let (text, _) = refused(given, &["adult1"], EarlierSignIns::Migrate);
            assert!(
                text.contains("--profile") && text.contains("adult1"),
                "{text}"
            );
        }
        let (text, _) = refused(Some("adult3"), &["adult1"], EarlierSignIns::Never);
        assert!(text.contains("adult3") && text.contains("adult1"), "{text}");
    }

    #[test]
    fn with_no_profile_the_remedy_names_only_commands_the_cli_has() {
        for (given, name) in [(None, "<NAME>"), (Some("adult1"), "adult1")] {
            let (_, add) = refused(given, &[], EarlierSignIns::Never);
            assert_eq!(add, format!("add one with `athena profiles add {name}`"));
            let (_, migrate) = refused(given, &[], EarlierSignIns::Migrate);
            assert!(migrate.starts_with(&add), "{migrate}");
            assert!(
                migrate.contains(&format!("`athena profiles migrate {name}`")),
                "{migrate}"
            );
            assert!(!migrate.contains("adopt"), "{migrate}");
        }
    }

    #[test]
    fn a_malformed_name_keeps_its_own_error() {
        let parsed = ProfileName::parse("Adult One").unwrap_err();
        let e = require_profile(
            Some("Adult One"),
            &configured(&[]),
            "athena",
            EarlierSignIns::Migrate,
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert_eq!(e.to_string(), parsed.to_string());
        assert_eq!(e.remedy(), parsed.remedy());
    }
}
