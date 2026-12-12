//! The `health-records/v1` profile: what every provider and insurer CLI of the
//! family emits, and what the records store reads. `DESIGN.md` at the
//! repository's root is the specification; this crate is its types.
//!
//! - [`bill`]: a provider's bills (§1.10): the code systems this profile
//!   owns, [`bill::Component`] and the builders of an Invoice's amounts.
//! - [`dto`]: [`Organization`] (`org-list/v1`), [`PatientContext`]
//!   (`patient-list/v1`), [`Provenance`] (`provenance/v1`) and
//!   [`RecordsExport`] (`records-export/v1`).
//! - [`stream`]: the `records-stream/v1` NDJSON stream, its
//!   [`RecordsWriter`] and [`RecordsReader`].
//! - [`profile`]: the flags that name a command's source, and the check of
//!   them ([`require_source`], [`require_profile`], §1.1).
//! - `logins` (feature `logins`): what a CLI keeps per profile, the rename of
//!   it, and the `profiles` subcommand (§1.1).
//! - [`export`]: `records export -o <DIR>`'s file.
//! - [`timestamp`]: RFC 3339 times compared as instants, for
//!   [`Provenance::current_at`].
//! - [`version`]: whether two versions are the same, and how a store files
//!   an incoming one ([`version::decide`]).
//!
//! Resources travel as [`RawResource`]: the server's own JSON text, so a
//! decimal keeps its spelling from source to store.

pub mod bill;
pub mod dto;
pub mod export;
#[cfg(feature = "logins")]
pub mod logins;
pub mod profile;
pub mod stream;
#[cfg(feature = "test-util")]
pub mod test_util;
pub mod timestamp;
pub mod version;

pub use dto::{
    org_list, patient_list, Organization, PatientContext, Provenance, ProvenanceSource,
    RecordsExport, SourceResource, LOGIN_PROFILES, PATIENT_LABELS, PROFILE, RECORDS_FILES,
    REGISTRATION,
};
pub use export::{create_export_file, ExportFile, EXPORT_FILE, INCOMPLETE_FILE};
pub use pk_med_fhir::RawResource;
pub use profile::{
    require_profile, require_source, Configured, EarlierSignIns, FlagHelp, ProfileFlag,
    ProfileState, RecordsSource, SourceFlags,
};
pub use stream::{
    Finished, Header, Item, RecordsReader, RecordsWriter, Skip, Source, StreamError, Trailer,
    TrailerError, END_SCHEMA, MAX_LINE_BYTES, STREAM_SCHEMA,
};
pub use timestamp::Timestamp;
