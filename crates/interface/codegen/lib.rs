#![feature(deref_patterns, iterator_try_collect, normalize_lexically)]

use std::path::{NormalizeError, PathBuf};

use nonempty_collections::NEVec;
use sysexits::ExitCode;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum FieldFault {
    #[display("is taken by position, and the shape holds no such field")]
    Absent,
    #[display("is taken by position, and the kernel fills it too")]
    Filled,
    #[display("is an identity, and the builder does not take it by position")]
    Unnamed,
    #[display("is marked as an identity, and its shape holds no kind")]
    Kindless,
    #[display("is taken by position more than once")]
    Duplicate,
    #[display("is required, and follows a field taken by position that can be left out")]
    Order,
    #[display("is marked to print keys of a field, and no builder whose record holds it holds that field as a map")]
    Unkeyed,
    #[display("is marked to print keys of a field that two builders hold as maps of different values")]
    Rekeyed,
    #[display("is marked to print keys of a field whose values hold that field again with no named shape between")]
    Recursive,
    #[display("is marked to attach a reference its builder cannot make of its own identity and a key, or cannot type")]
    Unattached,
    #[display("is marked to take a builder uncalled, and a word it holds no builder of that shape makes")]
    Uncalled,
    #[display("is a parameter, and its key spells no parameter of some language")]
    Unspelled,
    #[display("is a parameter, and some language names it as it names another parameter or its kernel")]
    Collides,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum BuilderFault {
    #[display("makes a shape that is neither a record nor a word")]
    Shape,
    #[display("makes a word and a record of one tag, and its record holds other than one plain field it takes by position, which options follow only where it can be left out")]
    Word,
    #[display("is named by no identifier some language spells, or by a word some language reserves")]
    Unspelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum KindFault {
    #[display("no builder makes a thing of that kind")]
    Absent,
    #[display("a field refers to it, and a builder holds its identity elsewhere than field `id` of the untagged record it makes, the one place each kernel reads a reference")]
    Misplaced,
    #[display("its builders make things of different shapes")]
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum NameFault {
    #[display("is referred to, and the description names no shape by it")]
    Unknown,
    #[display("names two things of one module")]
    Twice,
    #[display("is a union holding itself with no record, list, or map between")]
    Cycle,
    #[display("is the last segment of a module, and no JavaScript identifier spells it, or strict JavaScript reserves it")]
    Unspelled,
    #[display("is the last segment of two modules, the name each language exports a module by")]
    Shared,
    #[display("is referred to as requiring a field it holds as no optional field")]
    Narrowed,
    #[display("is the name each generated module binds its kernel under")]
    Kernel,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum CodegenError {
    #[error("the description holds a shape no generator reads")]
    Shape {
        #[from]
        source: serde_path_to_error::Error<serde_json::Error>,
    },
    #[error("field `{field}` of builder `{builder}` {fault}")]
    Field { builder: String, field: String, fault: FieldFault },
    #[error("builder `{builder}` {fault}")]
    Builder { builder: String, fault: BuilderFault },
    #[error("the description declares kind `{kind}`, and {fault}")]
    Kind { kind: String, fault: KindFault },
    #[error("name `{name}` {fault}")]
    Name { name: String, fault: NameFault },
    #[error("could not format the source generated for `{}`", file.display())]
    Format { file: PathBuf },
    #[error("`{}` is no JSON with comments and trailing commas, as TypeScript reads a config", config.display())]
    Text { config: PathBuf, source: jsonc_parser::errors::ParseError },
    #[error("`{}` holds no object of compiler options as TypeScript reads one", config.display())]
    Options { config: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{}` is no project as its build backend reads one: TOML holding `[project].name`, with `[build-system]` and `[tool]` in the forms each backend states", config.display())]
    Pyproject { config: PathBuf, source: Box<toml::de::Error> },
    #[error("`{}` extends `{extends}`, which names no config `tsc` finds", config.display())]
    Unresolved { config: PathBuf, extends: String },
    #[error("`{}` names `{}`, which rises above its root", config.display(), path.display())]
    Above { config: PathBuf, path: PathBuf, source: NormalizeError },
    #[error("`{}` states `rootDir` `{}`, which holds no `{}`, the folder the app's file must sit in", config.display(), root.display(), place.display())]
    Roots { config: PathBuf, root: PathBuf, place: PathBuf },
    #[error("`{}` extends itself through the configs it extends", config.display())]
    Circular { config: PathBuf },
}

impl From<CodegenError> for NEVec<CodegenError> {
    fn from(value: CodegenError) -> Self { Self::new(value) }
}

impl From<CodegenError> for ExitCode {
    fn from(value: CodegenError) -> Self {
        match value {
            CodegenError::Shape { source: _ }
            | CodegenError::Field { builder: _, field: _, fault: _ }
            | CodegenError::Builder { builder: _, fault: _ }
            | CodegenError::Kind { kind: _, fault: _ }
            | CodegenError::Name { name: _, fault: _ }
            | CodegenError::Format { file: _ } => Self::Software,
            CodegenError::Text { config: _, source: _ }
            | CodegenError::Options { config: _, source: _ }
            | CodegenError::Pyproject { config: _, source: _ }
            | CodegenError::Unresolved { config: _, extends: _ }
            | CodegenError::Above { config: _, path: _, source: _ }
            | CodegenError::Roots { config: _, root: _, place: _ }
            | CodegenError::Circular { config: _ } => Self::DataErr,
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod csharp;
mod description;
mod property;
pub mod python;
pub mod rust;
mod schema;
pub mod typescript;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use description::Description;
