use core::iter;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_path_to_error::Error;
use zirbana::errors::Refusal;
use zirbana::project::{Document, DocumentError, Project, Version};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn project(text: &str) -> Result<Project, DocumentError> { Project::from_json(text.replace("<version>", Version::VERSION).as_bytes()) }

pub fn decode(text: &str) -> Result<Document, DocumentError> { project(text).map(Project::into_document) }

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
