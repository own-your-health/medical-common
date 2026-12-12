//! The profile or the files a command reads (`DESIGN.md` §1.1): `--profile`
//! or `--files`, and nothing else.

mod source;

use pk_cli_config::profile::{self, ProfileName, Profiles, StoredProfile};
use pk_cli_core::CliError;

pub use source::{refuse_profile, require_source, NoHelp, RecordsSource, SourceFlags, SourceHelp};

/// Whether a CLI kept sign-ins before it had profiles, and so has a
/// `profiles migrate <NAME> …` to move them into one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EarlierSignIns {
    /// It has had profiles from its first release.
    Never,
    /// `profiles migrate <NAME> <these arguments>` moves the ones it names:
    /// `--org <ORG> --patient <ID>`. A profile is one login, and the earlier
    /// sign-ins can be several people's, so the remedy never offers a command
    /// that moves them all into one profile.
    Migrate(&'static str),
}

/// The profile named by `given`, the `--profile` flag, which must be
/// configured. A missing, empty, malformed or unknown name is exit 2, as
/// cli-common's `profile::require_without_adopt` gives it. With no profile
/// configured, the remedy of a CLI that has `profiles migrate` names it too.
///
/// What a command reads, writes or deletes for the profile is keyed by
/// [`StoredProfile::storage`], never by its name.
///
/// Call it before any keychain or network work.
pub fn require_profile(
    given: Option<&str>,
    configured: &Profiles,
    bin: &str,
    earlier: EarlierSignIns,
) -> Result<StoredProfile, CliError> {
    let name = profile::require_without_adopt(given, configured, bin).map_err(|e| {
        let EarlierSignIns::Migrate(which) = earlier else {
            return e;
        };
        if !configured.is_empty() {
            return e;
        }
        let name = match given.filter(|g| !g.is_empty()).map(ProfileName::parse) {
            None => "<NAME>".to_string(),
            Some(Ok(name)) => name.to_string(),
            // Its own error says what a name is.
            Some(Err(_)) => return e,
        };
        let add = e.remedy().unwrap_or_default().to_string();
        e.with_remedy(format!(
            "{add}, or, if {bin} was signed in before it had profiles, move that login's sign-ins \
             into it with `{bin} profiles migrate {name} {which}`"
        ))
    })?;
    configured.stored(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHICH: &str = "--org <ORG> --patient <ID>";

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
        assert_eq!(got.unwrap().name().as_str(), "adult1");
    }

    #[test]
    fn a_missing_name_lists_the_profiles_and_a_lone_one_is_not_picked() {
        for given in [None, Some("")] {
            let (text, _) = refused(given, &["adult1"], EarlierSignIns::Migrate(WHICH));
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
            assert!(
                add.contains(&format!("`athena profiles add {name}`")) && !add.contains("migrate"),
                "{add}"
            );
            let (_, migrate) = refused(given, &[], EarlierSignIns::Migrate(WHICH));
            assert!(migrate.starts_with(&add), "{migrate}");
            assert!(
                migrate.contains(&format!("`athena profiles migrate {name} {WHICH}`")),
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
            EarlierSignIns::Migrate(WHICH),
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert_eq!(e.to_string(), parsed.to_string());
        assert_eq!(e.remedy(), parsed.remedy());
    }
}
