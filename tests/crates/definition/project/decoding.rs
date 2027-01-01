use core::iter;
use std::io;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::Document;
use zirbana::errors::Refusal;
use zirbana::project::Version;
use zirbana_declarations::Backend;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn decode(text: &str) -> io::Result<Document> {
    let stated = Document::decode(text.replace("<version>", Version::VERSION).as_bytes()).map_err(io::Error::other)?;
    stated.compile().map_err(io::Error::other)
}

pub fn document(backend: &Backend) -> io::Result<Document> { decode(&backend.document()?.to_string()) }

#[track_caller]
pub fn assert_refused<T>(outcome: Result<T, NEVec<Refusal>>, want: &[&str], context: &str) {
    let refusals = outcome.err().map_or_default(Vec::from);
    let found = refusals.iter().map(|refusal| iter::once(&refusal.at).chain(&refusal.related).join(" <- ")).sorted_unstable().collect_vec();
    assert_eq!(found, want.iter().copied().sorted_unstable().collect_vec(), "{context}\n{}", refusals.iter().format("\n"));
}
