//! The document type, its slots over catalog and providers, and decode with each failure at its field.
#![feature(default_field_values)]

mod account;
mod app;
mod document;
mod local;

pub use account::{Account, Bucket, Capacity, Form, Member, Network, Repository, Secrets, Zone};
pub use app::{App, Image, Process, Queue, Reference, Request, Setting, Source};
pub use document::{Document, DocumentError, Environment, Machine, Schema, decoded};
pub use local::{Binary, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Scope};
