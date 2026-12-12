//! SMART App Launch for a standalone patient app, on cli-common's
//! `pk_cli_auth::oauth`. No SMART library of anyone else's.
//!
//! 1. [`discover`] the server's endpoints.
//! 2. [`begin`] a sign-in with a [`ScopeSet`]: PKCE S256, `state`, `aud`, the
//!    loopback redirect, or a registered `https` page that forwards to it
//!    ([`SmartApp::redirect_uri`]). Print and open [`SmartSignIn::url`], then
//!    [`SmartSignIn::wait_for_code`] and [`SmartSignIn::exchange`] it.
//! 3. Store the [`SmartSession`] under `RefreshLock::store_signin`: in the
//!    profile's [`ProfileSessions`], one vault entry per organization and
//!    patient ([`account`]), so the CLI reads one keychain item whatever
//!    the number of sign-ins. [`migrate_sessions`] moves sessions kept one
//!    keychain item each into a profile. Feature `browser` opens the
//!    sign-in in the profile's own Chrome profile ([`SignInWindow`]).
//! 4. A command starts with [`Renewer::fresh`], which renews a lapsed token
//!    under the refresh lock: a refresh token, or a registered client's signed
//!    JWT-bearer grant. It keeps the session it was given. Before a later
//!    request it calls [`Renewer::keep_fresh`] with it, and after a 401
//!    [`Renewer::after_refusal`], so it never goes on as another patient.
//!    [`register_dynamic_client`] registers the client and returns the session
//!    to store; [`Renewer::renew`] makes its first grant ([`JwtSigner`]; feature
//!    `rsa` adds an RS384 key, `RsaKey`).
//! 5. [`ProfileSessions::sign_out`] and [`ProfileSessions::remove`] end a
//!    sign-in at the server and delete it, for `auth logout` and `profiles
//!    remove` of a CLI whose server has a revocation endpoint.
//!
//! A CLI's `registration` command prints a [`Registration`], what to enter
//! in the vendor's developer form, one per registration; a command with no
//! client configured fails with [`missing_client`]; `info` and `auth status`
//! add a [`ClientStatus`] per registration ([`with_clients`]).
//!
//! What a vendor does differently goes in a [`VendorQuirks`]. Tokens never
//! appear in `Debug` output or messages. What to do after an error is its
//! remedy ([`remedy`]), not part of its message, so a CLI replaces it with
//! its own command.

pub mod assertion;
pub mod discovery;
pub mod launch;
pub mod profiles;
pub mod quirks;
pub mod register;
pub mod registration;
pub mod remedy;
pub mod renew;
#[cfg(feature = "rsa")]
pub mod rsa_key;
pub mod scopes;
pub mod session;
#[cfg(feature = "browser")]
pub mod window;

pub use assertion::{
    jwt_bearer_grant, signed_assertion, JwtSigner, DEFAULT_LIFETIME_SECS, JWT_BEARER,
    MAX_LIFETIME_SECS,
};
pub use discovery::{discover, SmartConfiguration};
pub use launch::{begin, LaunchRequest, SmartApp, SmartSignIn};
pub use pk_cli_auth::vault::{Held, Migration};
pub use profiles::{migrate_sessions, ProfileRemoved, ProfileSessions};
pub use quirks::{NoQuirks, VendorQuirks};
pub use register::{jwt_bearer_tokens, register_dynamic_client};
pub use registration::{
    missing_client, with_clients, ClientStatus, ClientType, Registration, StoredIn,
};
pub use renew::{Renewer, SignerFor};
#[cfg(feature = "rsa")]
pub use rsa_key::RsaKey;
pub use scopes::{ScopeSet, ScopeVersion};
pub use session::{
    account, decode_session, DynamicClient, LaunchContext, MemoryStore, SessionStore, SmartSession,
    SESSION_FORMAT,
};
#[cfg(feature = "browser")]
pub use window::SignInWindow;
