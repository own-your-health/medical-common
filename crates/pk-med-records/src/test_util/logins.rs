//! A config, a vault and [`Logins`] over them in a directory of the test's
//! own, so a CLI tests its sign-in, logout and removal against the real
//! checks.
//!
//! ```ignore
//! let at = TempLogins::new(BIN, &["adult1"]);
//! let logins = at.logins::<Config>();
//! let claim = logins.before_sign_in(&at.name("adult1"))?;
//! logins.rename(&at.name("adult1"), &at.name("adult3"))?;
//! assert!(keep(&logins, &claim, &session).is_err());
//! assert!(at.vault.names()?.is_empty());
//! ```

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pk_cli_auth::vault::{MemoryKeys, Vault};
use pk_cli_config::profile::ProfileName;
use pk_cli_config::ConfigStore;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Map, Value};

use crate::logins::Logins;

/// See the [module docs](self). Removed when dropped.
pub struct TempLogins {
    bin: String,
    dir: PathBuf,
    pub config: ConfigStore,
    /// Its key is [`keys`](Self::keys)', never the keychain's.
    pub vault: Vault,
    pub keys: Arc<MemoryKeys>,
}

impl TempLogins {
    /// With each of `profiles` configured, with no settings.
    pub fn new(bin: &str, profiles: &[&str]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "{bin}-logins-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = ConfigStore::new(bin)
            .with_override(Some(dir.join("config.json")))
            .with_lock_dir(&dir)
            .with_lock_wait(Duration::from_millis(200));
        let names: Map<String, Value> = profiles
            .iter()
            .map(|name| (name.to_string(), json!({})))
            .collect();
        config.save(&json!({ "profiles": names })).unwrap();
        let keys = Arc::new(MemoryKeys::new());
        TempLogins {
            bin: bin.into(),
            vault: Vault::new(Arc::clone(&keys), dir.join("vault")),
            dir,
            config,
            keys,
        }
    }

    /// `C` is the CLI's config type.
    pub fn logins<C: Serialize + DeserializeOwned>(&self) -> Logins<'_> {
        Logins::new::<C>(self.bin.as_str(), &self.config, Some(&self.vault)).unwrap()
    }

    pub fn name(&self, name: &str) -> ProfileName {
        ProfileName::parse(name).unwrap()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempLogins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
