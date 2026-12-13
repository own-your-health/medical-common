//! A sign-in as the keychain keeps it: one JSON item per (organization,
//! patient), account `smart/<organization>/<patient>`.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use pk_cli_auth::oauth::{TokenResponse, TokenSet};
use pk_cli_auth::vault::{Held, KEY_UNUSABLE};
use pk_cli_core::{CliError, Reason};
use pk_cli_secrets::{CredentialStore, Secret};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::Zeroize;

use crate::remedy;

/// The keychain account of a sign-in: `smart/<organization>/<patient>`, each
/// part with `%` and `/` percent-encoded, so two different pairs never name
/// one item (`a/b` and `c` against `a` and `b/c`). A FHIR id has neither
/// character, so a patient id is kept as it is.
pub fn account(organization: &str, patient: &str) -> String {
    format!(
        "smart/{}/{}",
        account_part(organization),
        account_part(patient)
    )
}

fn account_part(part: &str) -> String {
    part.replace('%', "%25").replace('/', "%2F")
}

/// The [`SmartSession::format`] this release writes, and the newest it reads.
pub const SESSION_FORMAT: u32 = 1;

fn first_format() -> u32 {
    1
}

/// What a SMART sign-in leaves to keep. `Debug` shows no token or key.
#[derive(Clone, Serialize, Deserialize)]
pub struct SmartSession {
    /// The item's shape: [`SESSION_FORMAT`] when written by this release. A
    /// release reading an item with a newer format refuses it rather than
    /// read it in its own shape and write it back.
    #[serde(default = "first_format")]
    pub format: u32,
    /// The CLI's organization id.
    pub organization: String,
    /// The launch context's patient, the FHIR `Patient.id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patient: Option<String>,
    /// The `fhirUser` of the person signed in, from the token response or
    /// the ID token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fhir_user: Option<String>,
    /// A random id of this sign-in, which each renewal keeps. It tells two
    /// people's sign-ins apart where the server names neither the patient nor
    /// the person ([`same_account`](Self::same_account)). Absent from one that
    /// a release before v0.6.17 stored, until its next renewal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_id: Option<String>,
    /// The FHIR base signed in to, normalized.
    pub fhir_base: String,
    /// The discovered issuer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    pub token_endpoint: String,
    /// The client the tokens were issued to.
    pub client_id: String,
    /// The scope asked for at sign-in. The scope granted is the token set's
    /// (`tokens.scope`), and a refresh asks for that
    /// ([`crate::VendorQuirks::refresh_scope`]).
    #[serde(default)]
    pub scope: String,
    pub tokens: TokenSet,
    /// A client registered for this sign-in (Epic's dynamic registration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_client: Option<DynamicClient>,
    /// When the server last refused a grant for this sign-in (Unix
    /// seconds); the next grant it accepts clears it. While it is set a
    /// status command can show the sign-in as refused, and
    /// [`crate::Renewer::fresh`] hands out no token without a grant first:
    /// the next use tries one, so a refusal the server takes back (one
    /// right after registration, say) costs no new sign-in. Recorded on a
    /// best-effort basis: a keychain that refuses the write leaves it
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_at: Option<u64>,
    /// A vendor's own state (a practice chosen at sign-in).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

impl SmartSession {
    /// The keychain account this session is stored under. A session with no
    /// patient in its launch context uses `_`.
    pub fn account(&self) -> String {
        account(&self.organization, self.patient.as_deref().unwrap_or("_"))
    }

    /// `Authorization: Bearer …` for a FHIR request.
    pub fn bearer(&self) -> Secret {
        Secret::new(self.tokens.access_token.clone())
    }

    /// Whether it can be renewed without the person: a refresh token, or a
    /// registered client that signs its own grant.
    pub fn renewable(&self) -> bool {
        self.tokens.refresh_token.is_some() || self.dynamic_client.is_some()
    }

    /// Whether `other` reads the same patient at the same server: a renewal
    /// of this sign-in, or a new one for the same patient. A command that
    /// started with one goes on with the other, and with no third
    /// ([`crate::Renewer`]). A sign-in whose launch context named no patient
    /// is told apart by the person signed in. When the server named neither,
    /// only a renewal of this very sign-in is the same
    /// ([`sign_in_id`](Self::sign_in_id)), and without an id only the same
    /// tokens are: another sign-in could be anyone's.
    pub fn same_account(&self, other: &SmartSession) -> bool {
        // An empty name names no one.
        fn name(s: &Option<String>) -> Option<&str> {
            s.as_deref().filter(|s| !s.is_empty())
        }
        let (patient, person) = (name(&self.patient), name(&self.fhir_user));
        self.organization == other.organization
            && self.fhir_base == other.fhir_base
            && patient == name(&other.patient)
            && (patient.is_some() || person == name(&other.fhir_user))
            && (patient.or(person).is_some() || self.renewal_of(other))
    }

    fn renewal_of(&self, other: &SmartSession) -> bool {
        match (&self.sign_in_id, &other.sign_in_id) {
            (Some(a), Some(b)) => a == b,
            _ => {
                let (a, b) = (&self.tokens, &other.tokens);
                a.access_token == b.access_token && a.refresh_token == b.refresh_token
            }
        }
    }

    /// Whether ending this one at the server ends `other` too
    /// (`pk_cli_auth::sign_out::SignOut::same`): the same access token, or the
    /// same refresh token. Any other is ended on its own: a server that gives a
    /// new refresh token at each renewal leaves nothing to tell them by, and an
    /// access token that a registered client signed for outlives the revocation
    /// of the one before. RFC 7009 answers 200 for a token already dead.
    pub fn same_sign_in(&self, other: &SmartSession) -> bool {
        let (a, b) = (&self.tokens, &other.tokens);
        a.access_token == b.access_token
            || (a.refresh_token.is_some() && a.refresh_token == b.refresh_token)
    }
}

impl fmt::Debug for SmartSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmartSession")
            .field("organization", &self.organization)
            .field("patient", &self.patient.is_some())
            .field("fhir_base", &self.fhir_base)
            .field("client_id", &self.client_id)
            .field("scope", &self.scope)
            .field("tokens", &self.tokens)
            .field("dynamic_client", &self.dynamic_client)
            .finish_non_exhaustive()
    }
}

/// A client registered for one sign-in (RFC 7591), which gets its access
/// tokens with a JWT it signs (RFC 7523). The key is opaque here: the CLI's
/// [`crate::JwtSigner`] made it and reads it. Zeroed on drop.
#[derive(Clone, Serialize, Deserialize)]
pub struct DynamicClient {
    pub client_id: String,
    /// The JWS algorithm the key signs with (`RS384`).
    pub alg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    /// The private key in the signer's own encoding (PKCS#8 DER in base64).
    key: String,
}

impl DynamicClient {
    pub fn new(
        client_id: impl Into<String>,
        alg: impl Into<String>,
        kid: Option<String>,
        key: Secret,
    ) -> Self {
        DynamicClient {
            client_id: client_id.into(),
            alg: alg.into(),
            kid,
            key: key.expose().to_string(),
        }
    }

    pub fn key(&self) -> Secret {
        Secret::new(self.key.clone())
    }
}

impl fmt::Debug for DynamicClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicClient")
            .field("client_id", &self.client_id)
            .field("alg", &self.alg)
            .finish_non_exhaustive()
    }
}

impl Drop for DynamicClient {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// SMART's launch context, from a token response (`patient`, `encounter`,
/// `need_patient_banner`) and its ID token's `fhirUser`, read unverified and
/// for display: the FHIR server, not this, decides access. `Debug` shows
/// which members are present, not their ids.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LaunchContext {
    pub patient: Option<String>,
    pub encounter: Option<String>,
    pub fhir_user: Option<String>,
    pub need_patient_banner: Option<bool>,
}

impl fmt::Debug for LaunchContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchContext")
            .field("patient", &self.patient.is_some())
            .field("encounter", &self.encounter.is_some())
            .field("fhir_user", &self.fhir_user.is_some())
            .field("need_patient_banner", &self.need_patient_banner)
            .finish()
    }
}

impl LaunchContext {
    pub fn from_response(response: &TokenResponse) -> Self {
        Self::from_parts(
            &response.extra,
            response.id_token.as_ref().map(Secret::expose),
        )
    }

    pub fn from_tokens(tokens: &TokenSet) -> Self {
        Self::from_parts(&tokens.extra, tokens.id_token.as_deref())
    }

    fn from_parts(extra: &Map<String, Value>, id_token: Option<&str>) -> Self {
        let text = |name: &str| extra.get(name).and_then(Value::as_str).map(str::to_string);
        let fhir_user = text("fhirUser").or_else(|| {
            id_token.and_then(pk_cli_auth::token::claims).and_then(|c| {
                c.get("fhirUser")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        });
        LaunchContext {
            patient: text("patient"),
            encounter: text("encounter"),
            fhir_user,
            need_patient_banner: extra.get("need_patient_banner").and_then(Value::as_bool),
        }
    }
}

/// Where sessions are kept: the keychain ([`CredentialStore`]), or memory for
/// a test ([`MemoryStore`]).
pub trait SessionStore {
    /// What is stored at `account`: nothing, a session, or one that can never
    /// be read ([`Held::Lost`]), which may only be removed or replaced. An
    /// error is none of these: the keychain did not give the key
    /// (`CliError::key_not_given`), or a newer release wrote the session.
    /// Nothing may be removed or replaced over an error.
    ///
    /// A store that wraps another passes this on. One that reads for itself
    /// must keep each error's `reason`, which is what tells the two apart.
    fn held(&self, account: &str) -> Result<Held<SmartSession>, CliError>;

    /// [`held`](Self::held), for a command that needs the session: a lost one
    /// is an error.
    fn load(&self, account: &str) -> Result<Option<SmartSession>, CliError> {
        self.held(account)?.into_result()
    }

    fn save(&self, session: &SmartSession) -> Result<(), CliError>;
    fn delete(&self, account: &str) -> Result<bool, CliError>;

    /// Whether a session may be saved now: an error when its profile is gone
    /// ([`ProfileSessions`](crate::ProfileSessions)). A
    /// [`Renewer`](crate::Renewer) asks while it holds the refresh lock,
    /// before it spends a refresh token whose replacement it could not
    /// store. A store with no profiles answers `Ok(())`, and one that wraps
    /// another passes the question on.
    fn may_save(&self) -> Result<(), CliError>;

    /// Whether a session may still be stored at `account`, readable or not:
    /// `false` when it was certainly removed, `true` when it may be there.
    /// [`Renewer::keep_fresh`](crate::Renewer::keep_fresh) asks before each
    /// request of a run, so a sign-in removed meanwhile ends it. It must be
    /// cheap and raise no keychain dialog. A store that cannot tell without one
    /// answers `true`, as [`CredentialStore`] does; one that wraps another
    /// passes the question on.
    fn may_be_stored(&self, account: &str) -> Result<bool, CliError>;
}

/// What a read of a store gave, as a session: the text of one that does not
/// read is lost, as an entry that does not decrypt is, and one a newer release
/// wrote is an error.
pub(crate) fn held_session(
    read: Result<Option<Secret>, CliError>,
) -> Result<Held<SmartSession>, CliError> {
    let lost = |e: &CliError| matches!(e.reason(), Some(r) if r == KEY_UNUSABLE || r == Reason::CredentialUnreadable);
    let session = match read {
        Ok(None) => return Ok(Held::Nothing),
        Ok(Some(text)) => decode_session(text.expose()),
        Err(e) => Err(e),
    };
    match session {
        Ok(session) => Ok(Held::Is(session)),
        Err(e) if lost(&e) => Ok(Held::Lost(e)),
        Err(e) => Err(e),
    }
}

/// Read a stored session. The error names a line and a column, never a
/// value (serde's own message would quote one: a token) and never the
/// account (it holds the patient's id). One that does not read has the reason
/// `CredentialUnreadable`. A newer [`SmartSession::format`] is looked at first and
/// refused with no reason, whatever the shape of the rest: it is not damaged, and
/// only this release cannot use it.
pub fn decode_session(text: &str) -> Result<SmartSession, CliError> {
    /// The stamp alone, which reads in any later shape.
    #[derive(Deserialize)]
    struct Stamp {
        #[serde(default)]
        format: Value,
    }
    let stamp: Option<Stamp> = serde_json::from_str(text).ok();
    let format = stamp.and_then(|s| s.format.as_u64()).unwrap_or_default();
    if format > u64::from(SESSION_FORMAT) {
        return Err(CliError::Keychain(format!(
            "a stored SMART session has format {format}, written by a newer release of this CLI \
             (this one reads up to {SESSION_FORMAT})"
        ))
        .with_remedy(remedy::UPDATE));
    }
    serde_json::from_str(text).map_err(|e| {
        CliError::Keychain(format!(
            "a stored SMART session does not read (line {}, column {})",
            e.line(),
            e.column()
        ))
        .because(Reason::CredentialUnreadable)
        .with_remedy(remedy::CLEAR_AND_SIGN_IN_AGAIN)
    })
}

/// The session as stored, stamped with this release's [`SESSION_FORMAT`]
/// whatever format it was read with: what is written is this release's
/// shape, and the stamp must say so.
pub(crate) fn encode_session(session: &SmartSession) -> Result<Secret, CliError> {
    let mut value = serde_json::to_value(session)
        .map_err(|_| CliError::Other("a SMART session did not serialize".into()))?;
    value["format"] = Value::from(SESSION_FORMAT);
    Ok(Secret::new(value.to_string()))
}

/// The keychain's error with the account, which holds the patient's id, put
/// as `smart/<organization>/…`. Its exit code, reason and remedy stay: they
/// tell a key that was not given from a session that is lost.
pub(crate) fn without_account(e: CliError, account: &str) -> CliError {
    let remedy = e.remedy().unwrap_or_default();
    if !e.message().contains(account) && !remedy.contains(account) {
        return e;
    }
    let shown = match account.rsplit_once('/') {
        Some((head, _)) => format!("{head}/…"),
        None => "a SMART session".to_string(),
    };
    let put = |text: &str| text.replace(account, &shown);
    let message = put(e.message());
    let mut said = match e.base() {
        CliError::Usage(_) => CliError::Usage(message),
        CliError::Auth(_) => CliError::Auth(message),
        CliError::NotFound(_) => CliError::NotFound(message),
        CliError::Upstream(_) => CliError::Upstream(message),
        CliError::ConfirmationRequired(_) => CliError::ConfirmationRequired(message),
        CliError::Keychain(_) => CliError::Keychain(message),
        CliError::Other(_) | CliError::Detailed(_) => CliError::Other(message),
    };
    if let Some(reason) = e.reason() {
        said = said.because(reason);
    }
    match e.remedy() {
        Some(remedy) => said.with_remedy(put(remedy)),
        None => said,
    }
}

/// One keychain item per session, written and read as JSON here rather than
/// through `get_json`, whose errors name the account and quote values.
impl SessionStore for CredentialStore {
    fn held(&self, account: &str) -> Result<Held<SmartSession>, CliError> {
        held_session(self.get(account).map_err(|e| without_account(e, account)))
    }

    fn save(&self, session: &SmartSession) -> Result<(), CliError> {
        let account = session.account();
        self.set(&account, &encode_session(session)?)
            .map_err(|e| without_account(e, &account))
    }

    fn delete(&self, account: &str) -> Result<bool, CliError> {
        CredentialStore::delete(self, account).map_err(|e| without_account(e, account))
    }

    fn may_save(&self) -> Result<(), CliError> {
        Ok(())
    }

    /// Always `true`: the keychain tells only by a read of the item, which can
    /// raise a dialog for each request. The next renewal finds it gone.
    fn may_be_stored(&self, _: &str) -> Result<bool, CliError> {
        Ok(true)
    }
}

/// Sessions in memory, for tests: nothing touches the keychain. It is
/// `Send + Sync`, as [`CredentialStore`] is, so it can stand in for the
/// keychain behind a `FhirClient::bearer_with` source. Each item is kept as
/// a [`Secret`], zeroized when replaced or dropped.
#[derive(Default)]
pub struct MemoryStore {
    items: Mutex<HashMap<String, Secret>>,
}

impl MemoryStore {
    /// The items, whether or not another thread panicked holding them: a
    /// map of strings has no half-done state to fear.
    fn items(&self) -> MutexGuard<'_, HashMap<String, Secret>> {
        self.items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SessionStore for MemoryStore {
    fn held(&self, account: &str) -> Result<Held<SmartSession>, CliError> {
        held_session(Ok(self
            .items()
            .get(account)
            .map(|text| Secret::new(text.expose()))))
    }

    fn save(&self, session: &SmartSession) -> Result<(), CliError> {
        let text = encode_session(session)?;
        self.items().insert(session.account(), text);
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, CliError> {
        Ok(self.items().remove(account).is_some())
    }

    fn may_save(&self) -> Result<(), CliError> {
        Ok(())
    }

    fn may_be_stored(&self, account: &str) -> Result<bool, CliError> {
        Ok(self.items().contains_key(account))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_stores_can_back_a_shared_bearer_source() {
        fn shareable<T: SessionStore + Send + Sync>() {}
        shareable::<MemoryStore>();
        shareable::<CredentialStore>();
    }

    #[test]
    fn two_pairs_never_share_an_account() {
        assert_eq!(account("org-1", "pat-1"), "smart/org-1/pat-1");
        assert_ne!(account("a/b", "c"), account("a", "b/c"));
        assert_eq!(account("a/b", "c"), "smart/a%2Fb/c");
        assert_ne!(account("a%2Fb", "c"), account("a/b", "c"));
    }

    fn stored(format: u32) -> String {
        format!(
            r#"{{"format":{format},"organization":"org-1","patient":"111111111","fhir_base":"https://fhir.example.test","token_endpoint":"https://fhir.example.test/token","client_id":"c","scope":"openid","tokens":{{"access_token":"synthetic-secret-token","token_type":"Bearer","obtained_at":0}}}}"#
        )
    }

    #[test]
    fn a_newer_format_is_refused_and_an_older_item_reads() {
        assert_eq!(decode_session(&stored(1)).unwrap().format, 1);
        let unversioned = stored(1).replace(r#""format":1,"#, "");
        assert_eq!(decode_session(&unversioned).unwrap().format, 1);
        let err = decode_session(&stored(2)).unwrap_err();
        assert!(err.to_string().contains("newer release"), "{err}");
        assert_eq!(err.remedy(), Some(crate::remedy::UPDATE));
        assert!(!err.message().contains("update"), "{err}");
    }

    /// A newer release can give the session another shape: it is still not called
    /// damaged, over which a CLI would remove it. Damage is no format of its own.
    #[test]
    fn a_newer_format_in_another_shape_is_not_damaged() {
        for text in [
            r#"{"format":2}"#,
            r#"{"format":2,"tokens":["synthetic-secret-token"],"organization":{"id":1}}"#,
            r#"{"tokens":null,"format":99}"#,
        ] {
            let err = decode_session(text).unwrap_err();
            assert_eq!(err.remedy(), Some(crate::remedy::UPDATE), "{err}");
            assert_eq!(err.reason(), None, "{err}");
            assert!(!err.to_string().contains("synthetic"), "{err}");
            let held = held_session(Ok(Some(Secret::new(text))));
            assert!(held.is_err(), "{text} was given as a session that can go");
        }
        for text in [
            "not json",
            "[]",
            r#"{"format":1}"#,
            r#"{"format":"2"}"#,
            r#"{"version":1,"access_token":"synthetic-secret-token"}"#,
        ] {
            let held = held_session(Ok(Some(Secret::new(text)))).unwrap();
            assert!(matches!(held, Held::Lost(_)), "{text}");
        }
    }

    #[test]
    fn every_write_stamps_this_releases_format() {
        let store = MemoryStore::default();
        let mut session = decode_session(&stored(1)).unwrap();
        session.format = 0;
        store.save(&session).unwrap();
        let value: Value =
            serde_json::from_str(store.items()[&session.account()].expose()).unwrap();
        assert_eq!(value["format"], SESSION_FORMAT);
    }

    #[test]
    fn a_session_that_does_not_read_names_no_value() {
        let broken = stored(1).replace(
            r#""obtained_at":0"#,
            r#""obtained_at":"synthetic-secret-token""#,
        );
        let err = decode_session(&broken).unwrap_err();
        assert_eq!(err.remedy(), Some(crate::remedy::CLEAR_AND_SIGN_IN_AGAIN));
        assert!(!err.message().contains("sign in"), "{err}");
        let err = err.to_string();
        assert!(!err.contains("synthetic-secret-token"), "{err}");
        assert!(!err.contains("111111111"), "{err}");
    }

    #[test]
    fn a_keychain_error_names_no_patient() {
        let account = account("org-1", "111111111");
        let err = without_account(
            CliError::Keychain(format!(
                "stored item `{account}` under `piekstra.x` is damaged"
            )),
            &account,
        );
        let text = err.to_string();
        assert!(!text.contains("111111111"), "{text}");
        assert!(text.contains("smart/org-1/…"), "{text}");
    }

    #[test]
    fn a_keychain_error_keeps_what_tells_it_apart() {
        let account = account("org-1", "111111111");
        let e = CliError::Auth(format!("macOS refused the read of `{account}`"))
            .because(Reason::KeyNotRead)
            .with_remedy(format!("allow the read of {account}"));
        let put = without_account(e, &account);
        assert_eq!(put.exit_code(), 3);
        assert!(put.key_not_given());
        assert_eq!(put.message(), "macOS refused the read of `smart/org-1/…`");
        assert_eq!(put.remedy(), Some("allow the read of smart/org-1/…"));
        assert!(held_session(Err(put)).is_err());
    }

    #[test]
    fn two_sign_ins_are_told_apart_by_what_the_server_gave() {
        let one = decode_session(&stored(1)).unwrap();
        let mut other = one.clone();
        other.tokens.access_token = "synthetic-second".into();
        assert!(one.same_sign_in(&one.clone()) && !one.same_sign_in(&other));
        // Two tokens a registered client signed for: ending one leaves the other.
        let client = || {
            Some(DynamicClient::new(
                "c-1",
                "RS384",
                None,
                Secret::new("synthetic"),
            ))
        };
        let (mut a, mut b) = (one.clone(), other.clone());
        a.dynamic_client = client();
        b.dynamic_client = client();
        assert!(!a.same_sign_in(&b));
        other.tokens.refresh_token = Some("synthetic-refresh".into());
        assert!(!one.same_sign_in(&other));
        let mut renewed = other.clone();
        renewed.tokens.access_token = "synthetic-third".into();
        assert!(other.same_sign_in(&renewed));
    }

    #[test]
    fn a_sign_in_that_names_no_one_is_only_ever_itself() {
        let mut one = decode_session(&stored(1)).unwrap();
        let mut other = one.clone();
        other.tokens.access_token = "synthetic-second".into();
        assert!(one.same_account(&other), "the same patient");
        for none in [Some(String::new()), None] {
            (one.patient, other.patient) = (none.clone(), none);
            assert!(one.same_account(&one.clone()) && !one.same_account(&other));
        }
        one.sign_in_id = Some("a".into());
        assert!(!one.same_account(&other) && !other.same_account(&one));
        other.sign_in_id = Some("b".into());
        assert!(!one.same_account(&other));
        other.sign_in_id = Some("a".into());
        assert!(one.same_account(&other), "a renewal");
        other.fhir_user = Some("Person/one".into());
        assert!(!one.same_account(&other));
        one.fhir_user = Some("Person/one".into());
        other.sign_in_id = None;
        assert!(one.same_account(&other), "the same person");
    }
}
