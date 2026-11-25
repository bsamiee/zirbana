//! The document type, its slots over catalog and providers, and decode with each failure at its field.
#![feature(default_field_values, deref_patterns, iterator_try_collect)]

mod account;
mod app;
mod document;
mod environment;
mod local;

pub use account::{Account, Bucket, Capacity, Member, Network, Repository, Secrets, Zone};
pub use app::{App, Image, Named, Objects, Process, Queue, Receive, Reference, Request, Setting, Source, Stream, given, shared, variable};
pub use document::{Document, DocumentError, Schema, decoded};
pub use environment::{Environment, Hosting, Instance, Machine, Part, Place, Route, Scheduling, Serve, Set, Ssh, Target};
pub use local::{Binary, CommandLine, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Program, Scope};
