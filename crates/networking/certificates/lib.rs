#![feature(default_field_values, mut_restriction)]
#![cfg_attr(feature = "acme", feature(error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "acme")]
pub mod acme;
mod authority;
mod certificate;
mod names;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use authority::{Authority, AuthorityError, Scope, Trust};
pub use certificate::{Certificate, CertificateError, ExternalAccountKey, PrivateKey};
pub use names::{Domain, InvalidName, SubjectName};
