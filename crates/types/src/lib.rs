#![feature(adt_const_params, default_field_values)]

// --- [COMPOSITION] ---------------------------------------------------------------------

mod host;
mod identity;
mod keep;
mod measure;
mod refusal;
mod tagged;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use host::{Os, Scope, Supervisor};
pub use identity::{Domain, Folder, Generated, Host, Id, Key, Kind, MIGRATOR, MOVER, Name, Origin, Owner, Part, ProcessReference, Thing, ZoneId, reserved};
pub use keep::{Attempts, Command, ExecProbe, Http, HttpPath, HttpProbe, Keep, Lifetime, Ready, Renew, Restart, Signal, Start, Stop, TcpProbe};
pub use measure::{Days, Duration, Size};
pub use refusal::{By, Category, Field, Refusal, Row, Rule, Secret, Subject, Vendor, grouped, repeated};
pub use tagged::{ExternallyTagged, Object, Strict, Tagged, Word, read};
