//! Names, identities, keep, lifetimes, measures, refusals, and the traits of procedures.
#![feature(adt_const_params, default_field_values, deref_patterns)]

mod identity;
mod keep;
mod measure;
mod refusal;
mod tagged;

pub use identity::{Domain, Host, Id, Key, Kind, Name, Owner, ProcessReference, ZoneId};
pub use keep::{Attempts, Command, ExecProbe, Http, HttpPath, HttpProbe, Keep, Lifetime, Ready, Renew, Restart, Signal, Start, Stop, TcpProbe};
pub use measure::{Duration, Size};
pub use refusal::{By, Field, Refusal, Row, Rule, Subject, Supervisor};
pub use tagged::{ExternallyTagged, Object, Tagged, Word};
