//! The document type, its slots over catalog and providers, and decode with each failure at its field.
#![feature(adt_const_params, default_field_values)]

mod app;
mod document;
mod local;

pub use app::{App, Image, Process, Queue, Reference, Request, Setting, Source};
pub use document::{Document, DocumentError, Schema, decoded};
pub use local::{Binary, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Scope};
