//! The document a definition prints: its shape, and its decode with each failure named by field.
//!
//! The schema of that shape is the interface description: `x-zirbana` of a shape names its builder, the module that exports it, and its positional fields in order,
//! and `x-zirbana` of a field names what the kernel fills it with.

use nutype::nutype;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Deserializer;
use serde_path_to_error::{Error, Track};

/// Release of the engine, the one schema it reads.
const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// What a refused value is not, in the words its refusal prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Rule {
    #[display("a name: a letter, then lowercase letters, digits, and inner hyphens, 63 characters at most")]
    Name,
    #[display("the schema of this engine, `{ENGINE}`")]
    Schema,
}

/// A value the model refuses, with the rule it broke.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{found}` is not {rule}")]
pub struct Refusal {
    pub rule: Rule,
    /// The value as written.
    pub found: String,
}

/// A name a writer chose for one thing of a backend, which becomes a host name of a route, a unit name, and a label.
#[nutype(validate(with = named, error = Refusal), derive(Debug, AsRef, Deserialize))]
pub struct Name(String);

/// Mark of a document this release printed: its `schema` equals the engine's version.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Schema;

impl TryFrom<String> for Schema {
    type Error = Refusal;

    fn try_from(value: String) -> Result<Self, Self::Error> { (value == ENGINE).then_some(Self).ok_or(Refusal { rule: Rule::Schema, found: value }) }
}

/// One backend as its definition printed it.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": "backend", "module": "zirbana", "positional": ["backend"] }))]
pub struct Document {
    /// Release that printed this document.
    #[schemars(with = "String", extend("x-zirbana" = { "fill": "version" }))]
    pub schema: Schema,
    /// Name of the backend, which marks everything made for it.
    #[schemars(with = "String")]
    pub backend: Name,
}

fn named(name: &str) -> Result<(), Refusal> {
    match name.as_bytes() {
        [b'a'..=b'z', rest @ ..] if rest.len() < 63 && rest.last() != Some(&b'-') && rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) => Ok(()),
        [] | [_, ..] => Err(Refusal { rule: Rule::Name, found: name.to_owned() }),
    }
}

/// Decodes one document, or names the field that refused.
///
/// # Errors
/// The error holds the path of the first field the shape refuses, or the root for a missing key and for input after the document.
pub fn decoded(document: &[u8]) -> Result<Document, Error<serde_json::Error>> {
    let (mut json, mut track) = (Deserializer::from_slice(document), Track::new());
    Document::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|decoded| json.end().map(|()| decoded)).map_err(|source| Error::new(track.path(), source))
}
