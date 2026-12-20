#[cfg(feature = "application")]
use std::path::PathBuf;
#[cfg(feature = "application")]
use std::process::ExitStatus;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg(feature = "declaration")]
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
    #[display("is marked to print keys of a field, and no builder whose record holds it outside a list holds that field as a map")]
    Unkeyed,
    #[display("is marked to print keys of a field that two builders hold as maps of different values")]
    Rekeyed,
    #[display("is marked to print keys of a field whose map values cycle through a keyed field with no named shape between")]
    Recursive,
    #[display("is marked to attach a reference whose row shape conflicts across builders, or that its builder cannot make of its own identity and a key, or cannot type")]
    Unattached,
    #[display("is marked to take a builder uncalled outside a direct union or list item, holds no words, or holds a word no builder of that shape makes")]
    Uncalled,
    #[display("is a parameter, and its key spells no parameter of some language")]
    Unspelled,
    #[display("is a parameter, and some language names it as it names another parameter, its kernel, or a generated binding")]
    Collides,
}

#[cfg(feature = "declaration")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum BuilderFault {
    #[display("makes a shape that is neither a record nor a word")]
    Shape,
    #[display("makes a word and a record of one tag, and its record requires one plain positional argument followed only by optional settings")]
    Word,
    #[display("is named by no identifier some language spells, or by a word some language reserves")]
    Unspelled,
}

#[cfg(feature = "declaration")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum KindFault {
    #[display("no builder makes a thing of that kind")]
    Absent,
    #[display("a field refers to it, and a builder holds its identity elsewhere than field `id` of the untagged record it makes, the one place each kernel reads a reference")]
    Misplaced,
    #[display("its builders make things of different shapes")]
    Split,
}

#[cfg(feature = "declaration")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum NameFault {
    #[display("is referred to, and the description names no shape by it")]
    Unknown,
    #[display("names more than one definition, binding in one module, or builder making the same shape")]
    Twice,
    #[display("refers to itself with no record, list, or map between")]
    Cycle,
    #[display("is reserved or cannot be written as a TypeScript or Python identifier")]
    Unspelled,
    #[display("is the last segment of two modules, the name each language exports a module by")]
    Shared,
    #[display("is referred to as requiring a field it holds as no optional field")]
    Narrowed,
    #[display("is the name a generated module binds its kernel under")]
    Kernel,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[cfg(feature = "application")]
#[derive(Debug, thiserror::Error)]
pub enum ToolFailure {
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("exited with {status}: {diagnostic}")]
    Exited { status: ExitStatus, diagnostic: String },
    #[error("{0}")]
    Diagnostic(String),
    #[error("printed malformed project data")]
    Output(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error("could not encode project input")]
    Input(#[source] serde_json::Error),
    #[error("printed an incomplete result: {0}")]
    Incomplete(&'static str),
}

#[cfg(feature = "application")]
#[derive(Debug, derive_more::Display)]
pub enum RustModuleHolder {
    #[display("its library")]
    Library,
    #[display("its dependency `{_0}`")]
    Dependency(String),
    #[display("its own module `{}`", _0.display())]
    Module(PathBuf),
}

#[cfg(feature = "declaration")]
#[derive(Debug, thiserror::Error)]
pub(crate) enum SchemaFault {
    #[error("expected a root schema title")]
    Title,
    #[error("a union must contain a schema")]
    Empty,
    #[error("the annotated kind or property has an unsupported spelling")]
    Spelling,
    #[error("required properties need a record or a record reference, and definitions belong to the root")]
    Placement,
    #[error("a forbidden combination must name at least two required properties")]
    Exclusive,
    #[error("the intersection must wrap one schema without a competing shape or annotation")]
    Intersection,
    #[error("the reference must name a local definition")]
    Reference,
    #[error("the object must describe a record or a map with one value shape")]
    Object,
    #[error("the generator cannot represent this combination of schema shapes")]
    Shape,
}
