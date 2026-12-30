#![feature(mut_restriction)]
#![cfg_attr(feature = "acme", feature(default_field_values, error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "acme")]
pub mod acme;
mod authority;
mod certificate;
mod names;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use authority::{Authority, AuthorityError, Scope, Trust};
pub use certificate::{Certificate, CertificateError, PrivateKey};
pub use names::{Domain, InvalidName, SubjectName};
