//! The document type, its slots over catalog and providers, and decode with each failure at its field.
#![feature(default_field_values, deref_patterns, iterator_try_collect)]

mod app;
mod document;
mod environment;
mod local;
mod slots;

pub use app::{App, Identity, Image, Named, Objects, Process, Queue, Receive, Reference, Request, Setting, Source, Steady, Stream, given, shared, variable};
pub use document::{Document, DocumentError, Schema, decoded};
pub use environment::{Environment, Instance, Machine, Move, On, Place, Route, Scheduling, Serve, Set, Ssh, Target, answered, category};
pub use local::{Binary, CommandLine, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Program, Scope};
pub use slots::{Bucket, Capacity, Member, Network, Zone, offered};
