use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde_path_to_error::Error;
use zirbana::errors::Refusal;
use zirbana::project::{Document, DocumentError};

use crate::fixtures::decode;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn checked(text: &str) -> Result<Result<Document, NEVec<Refusal>>, Error<serde_json::Error>> {
    match decode(text) {
        Ok(document) => Ok(Ok(document)),
        Err(DocumentError::Rules { diagnostics, .. }) => Ok(Err(diagnostics.into_nonempty_iter().map(|diagnostic| diagnostic.refusal).collect())),
        Err(DocumentError::Shape(source)) => Err(source),
    }
}

#[track_caller]
pub(crate) fn assert_refusals<T>(text: &str, check: impl FnOnce(&str) -> Result<Result<T, NEVec<Refusal>>, Error<serde_json::Error>>, want: &[Refusal], context: &str) {
    let ordered = |mut refusals: Vec<Refusal>| {
        refusals.sort_by_cached_key(|refusal| format!("{refusal:?}"));
        refusals
    };
    let refused = check(text).map(|checked| checked.map_or_else(|refusals| ordered(refusals.into()), |_| Vec::new()));
    assert_eq!(refused.map_err(|cause| cause.to_string()), Ok(ordered(want.to_vec())), "{context}: {text}");
}
