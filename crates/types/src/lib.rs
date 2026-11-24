//! Document shapes, the interface description derived from them, and the traits of procedures.
#![feature(adt_const_params)]

mod document;
mod identity;
mod keep;
mod local;
mod measure;
mod refusal;

pub use document::{Document, Schema, decoded};
pub use identity::{Id, Kind, Name};
pub use keep::{Attempts, Command, ExecProbe, Http, HttpPath, HttpProbe, Keep, Lifetime, Ready, Renew, Restart, Signal, Start, Stop, TcpProbe};
pub use local::{Binary, Container, Daemon, Docker, Limits, Local, Logs, Scope};
pub use measure::{Duration, Size};
pub use refusal::{DocumentError, Refusal, Rule};
