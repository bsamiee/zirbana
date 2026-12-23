#![cfg_attr(any(feature = "application", feature = "declaration"), feature(deref_patterns))]
#![cfg_attr(feature = "application", feature(normalize_lexically))]

use std::path::PathBuf;

#[cfg(feature = "application")]
pub mod application;
#[cfg(feature = "declaration")]
pub mod declaration;
pub mod errors;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: PathBuf,
    pub source: String,
}

#[cfg(any(feature = "application", feature = "declaration"))]
#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
fn formatted<L: genco::lang::Lang>(tokens: &genco::Tokens<L>) -> String
where L::Config: Default {
    tokens.to_file_string().expect("generated source has balanced tokens")
}

#[cfg(feature = "declaration")]
#[derive(Debug, thiserror::Error)]
pub enum DeclarationError {
    #[error("the description{} holds a shape no generator reads", definition.as_ref().map_or_else(String::new, |name| format!(" at `$defs.{name}`")))]
    Shape {
        definition: Option<String>,
        #[source]
        source: serde_path_to_error::Error<serde_json::Error>,
    },
    #[error("field `{field}` of builder `{builder}` {fault}")]
    Field { builder: String, field: String, fault: errors::FieldFault },
    #[error("builder `{builder}` {fault}")]
    Builder { builder: String, fault: errors::BuilderFault },
    #[error("the description declares kind `{kind}`, and {fault}")]
    Kind { kind: String, fault: errors::KindFault },
    #[error("name `{name}` {fault}")]
    Name { name: String, fault: errors::NameFault },
}

#[cfg(feature = "declaration")]
impl From<DeclarationError> for nonempty_collections::NEVec<DeclarationError> {
    fn from(value: DeclarationError) -> Self { Self::new(value) }
}

#[cfg(feature = "declaration")]
impl From<&DeclarationError> for sysexits::ExitCode {
    fn from(_: &DeclarationError) -> Self { Self::DataErr }
}
