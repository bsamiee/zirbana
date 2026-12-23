use zirbana::errors::{Refusal, Subject};
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Project};
use zirbana::reference::Kind;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn project(text: &str) -> Result<Project, DocumentError> { Project::from_json(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes()) }

pub(crate) fn decode(text: &str) -> Result<Document, DocumentError> { project(text).map(Project::into_document) }

pub(crate) fn thing(kind: Kind, name: &str) -> Result<Subject, Refusal> { Name::try_new(name).map(|name| Subject::Thing { kind, name }) }
