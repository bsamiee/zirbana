//! The interface description as every generator reads it: each module, the builders it exports, and where each field of a builder's shape takes its value from.

use core::iter;
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

/// Each way the description fails to become builders.
#[derive(Debug, thiserror::Error)]
pub enum CodegenError {
    #[error("the description holds a shape no generator reads")]
    Shape {
        #[from]
        source: serde_path_to_error::Error<serde_json::Error>,
    },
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
    /// The builder takes it by position, and the kernel fills it too.
    #[display("is taken by position, and the kernel fills it too")]
    Filled,
    /// The shape holds it, and no argument and no kernel value fills it.
    #[display("is neither taken by position nor filled by the kernel")]
    Unfilled,
}

/// The shapes the description names under `$defs`, beside its root shape.
#[derive(Debug, Deserialize)]
struct Named<'description> {
    #[serde(borrow, rename = "$defs", default)]
    shapes: BTreeMap<&'description str, Shape<'description>>,
}

/// One shape of the description, as far as a builder reads it.
#[derive(Debug, Deserialize)]
struct Shape<'description> {
    #[serde(rename = "description")]
    doc: &'description str,
    #[serde(borrow)]
    properties: BTreeMap<&'description str, Property<'description>>,
    #[serde(borrow, rename = "x-zirbana")]
    builder: Declared<'description>,
}

/// `x-zirbana` of a shape: the builder that declares it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared<'description> {
    builder: &'description str,
    module: &'description str,
    #[serde(borrow)]
    positional: Vec<&'description str>,
}

/// One field of a shape.
#[derive(Debug, Deserialize)]
struct Property<'description> {
    #[serde(rename = "description")]
    doc: &'description str,
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(rename = "x-zirbana")]
    extension: Option<Extension>,
}

/// `x-zirbana` of a field: what the kernel fills it with.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extension {
    fill: Fill,
}

/// JSON type of a field.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    String,
}

/// A value the kernel of each language holds.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Fill {
    /// Release of the declaring package, which a document states as its schema.
    Version,
}

/// Where one field of a builder takes its value from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Place<'description> {
    /// An argument of the builder: what it means, and its type.
    Argument { doc: &'description str, kind: Kind },
    /// A value of the kernel.
    Kernel(Fill),
}

/// One builder, its text borrowed from the description: each field of its shape placed, the arguments first in call order.
#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: &'description str,
    pub(crate) fields: Vec<(&'description str, Place<'description>)>,
}

/// Reads every builder the description declares, at its root and under `$defs`, grouped by the module that exports it.
pub(crate) fn modules(description: &Value) -> Result<BTreeMap<&str, Vec<Builder<'_>>>, CodegenError> {
    let Named { shapes } = serde_path_to_error::deserialize(description)?;
    iter::once(serde_path_to_error::deserialize(description)).chain(shapes.into_values().map(Ok)).try_fold(BTreeMap::<_, Vec<_>>::new(), |mut modules, shape| {
        let Shape { doc, mut properties, builder: Declared { builder: name, module, positional } } = shape?;
        let refused = |field: &str, fault| CodegenError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
        let arguments = positional
            .into_iter()
            .map(|field| match properties.remove_entry(field) {
                Some((field, Property { doc: meaning, kind, extension: None })) => Ok((field, Place::Argument { doc: meaning, kind })),
                Some((field, Property { doc: _, kind: _, extension: Some(_) })) => Err(refused(field, Fault::Filled)),
                None => Err(refused(field, Fault::Absent)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let fields = arguments
            .into_iter()
            .map(Ok)
            .chain(
                properties
                    .into_iter()
                    .map(|(field, Property { doc: _, kind: _, extension })| extension.map(|Extension { fill }| (field, Place::Kernel(fill))).ok_or_else(|| refused(field, Fault::Unfilled))),
            )
            .collect::<Result<Vec<_>, _>>()?;
        modules.entry(module).or_default().push(Builder { name, doc, fields });
        Ok(modules)
    })
}
