//! Names, identities, keep, lifetimes, measures, refusals, and the traits of procedures.
#![feature(adt_const_params)]

mod forms;
mod identity;
mod keep;
mod measure;
mod refusal;

pub use forms::{Formed, Forms, Object};
pub use identity::{Id, Key, Kind, Name, Owner};
pub use keep::{Attempts, Command, ExecProbe, Http, HttpPath, HttpProbe, Keep, Lifetime, Ready, Renew, Restart, Signal, Start, Stop, TcpProbe};
pub use measure::{Duration, Size};
pub use refusal::{Field, Refusal, Rule, Supervisor, Unbaked};
