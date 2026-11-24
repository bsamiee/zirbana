//! The interface description as each generator reads it: a builder, its module, and where each field of its shape takes its value from.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

/// Each way the description fails to become builders.
#[derive(Debug, thiserror::Error)]
pub enum CodegenError {
    #[error("the description holds a shape no generator reads")]
    Shape { source: serde_path_to_error::Error<serde_json::Error> },
    #[error("field `{field}` of builder `{builder}` {fault}")]
    Field { builder: String, field: String, fault: Fault },
    #[error("could not format the generated source")]
    Format,
}

/// What is wrong with where one field of a builder takes its value from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Fault {
    /// The builder takes it by position, and its shape holds no such field.
    #[display("is taken by position, and the shape holds no such field")]
    Absent,
    /// The shape holds it, and no argument and no kernel value fills it.
    #[display("is neither taken by position nor filled by the kernel")]
    Unfilled,
}

/// One shape of the description, as far as a builder reads it.
#[derive(Debug, Deserialize)]
struct Shape {
    description: String,
    properties: BTreeMap<String, Property>,
    #[serde(rename = "x-zirbana")]
    builder: Declared,
}

/// `x-zirbana` of a shape: the builder that declares it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    builder: String,
    module: String,
    positional: Vec<String>,
}

/// One field of a shape.
#[derive(Debug, Deserialize)]
pub(crate) struct Property {
    pub(crate) description: String,
    #[serde(rename = "type")]
    pub(crate) kind: Kind,
    #[serde(rename = "x-zirbana")]
    field: Option<Field>,
}

/// JSON type of a field.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    String,
}

/// `x-zirbana` of a field: what the kernel fills it with.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    fill: Fill,
}

/// A value the kernel of each language holds.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Fill {
    /// Release of the declaring package, which a document states as its schema.
    Version,
}

/// One builder with each field of its shape placed: taken by position in call order, or filled by the kernel.
#[derive(Debug)]
pub(crate) struct Builder {
    pub(crate) name: String,
    pub(crate) module: String,
    pub(crate) description: String,
    pub(crate) positional: Vec<(String, Property)>,
    pub(crate) filled: Vec<(String, Fill)>,
}

/// Reads the builder a description declares, and places every field of its shape.
pub(crate) fn builder(description: &Value) -> Result<Builder, CodegenError> {
    let Shape { description, mut properties, builder: Declared { builder, module, positional } } = serde_path_to_error::deserialize(description).map_err(|source| CodegenError::Shape { source })?;
    let positional = positional
        .into_iter()
        .map(|field| properties.remove(&field).map(|property| (field.clone(), property)).ok_or_else(|| CodegenError::Field { builder: builder.clone(), field, fault: Fault::Absent }))
        .collect::<Result<Vec<_>, _>>()?;
    let filled = properties
        .into_iter()
        .map(|(field, property)| match property.field {
            Some(Field { fill }) => Ok((field, fill)),
            None => Err(CodegenError::Field { builder: builder.clone(), field, fault: Fault::Unfilled }),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Builder { name: builder, module, description, positional, filled })
}
