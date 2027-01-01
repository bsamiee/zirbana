use core::iter;
use std::io;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_path_to_error::Error;
use zirbana::errors::Refusal;
use zirbana::project::Version;
use zirbana::{Document, DocumentError, Project};
use zirbana_declarations::Backend;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn decode(text: &str) -> Result<Document, DocumentError> { Project::from_json(text.replace("<version>", Version::VERSION).as_bytes()).map(Project::into_document) }
pub fn document(backend: &Backend) -> io::Result<Document> { decode(&backend.document()?.to_string()).map_err(io::Error::other) }

pub fn checked(text: &str) -> Result<Result<Document, NEVec<Refusal>>, Error<serde_json::Error>> {
    match decode(text) {
        Ok(document) => Ok(Ok(document)),
        Err(DocumentError::Rules { refusals, .. }) => Ok(Err(refusals)),
        Err(DocumentError::Shape(source)) => Err(source),
    }
}

#[track_caller]
pub fn assert_refused<T>(outcome: Result<T, NEVec<Refusal>>, want: &[&str], context: &str) {
    let refusals = outcome.err().map_or_default(Vec::from);
    let found = refusals.iter().map(|refusal| iter::once(&refusal.at).chain(&refusal.related).join(" <- ")).sorted_unstable().collect_vec();
    assert_eq!(found, want.iter().copied().sorted_unstable().collect_vec(), "{context}\n{}", refusals.iter().format("\n"));
}
