//! Document shapes, the interface description derived from them, and the traits of procedures.
#![feature(adt_const_params)]

mod app;
mod document;
mod identity;
mod keep;
mod local;
mod measure;
mod refusal;

pub use app::{App, Base, Crate, Dotnet, Files, Image, Package, Postgres, Process, Queue, Reference, Request, Setting, Source, Structure};
pub use document::{Document, Schema, decoded};
pub use identity::{Id, Key, Kind, Name, Owner};
pub use keep::{Attempts, Command, ExecProbe, Http, HttpPath, HttpProbe, Keep, Lifetime, Ready, Renew, Restart, Signal, Start, Stop, TcpProbe};
pub use local::{Binary, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Scope};
pub use measure::{Duration, Size};
pub use refusal::{DocumentError, Field, Refusal, Rule, Supervisor, Unbaked};
