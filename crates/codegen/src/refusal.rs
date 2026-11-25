//! Each way the description fails to become builders, named by what a refusal names, and each way an app's configs leave its file no folder.

use std::io;
use std::path::{NormalizeError, PathBuf};

use zirbana_types::Key;

/// Each way the description fails to become builders, and each way an app's configs leave its file no folder.
#[derive(Debug, thiserror::Error)]
pub enum CodegenError {
    #[error("`{}` could not be read", config.display())]
    Unread { config: PathBuf, source: io::Error },
    #[error("`{}` is no config as TypeScript reads one: JSON with comments and trailing commas, holding an object of compiler options", config.display())]
    Config { config: PathBuf, source: jsonc_parser::errors::ParseError },
    #[error("`{}` names no package as uv reads one: `[project].name`, and one module as `module-name` of `[tool.uv.build-backend]` where it states one", config.display())]
    Project { config: PathBuf, source: Box<toml::de::Error> },
    #[error("`{}` extends `{extends}`, a package, whose config the engine finds no path to", config.display())]
    Package { config: PathBuf, extends: String },
    #[error("`{}` extends itself through the configs it extends", config.display())]
    Circular { config: PathBuf },
    #[error("`{}` names `{}`, which rises above its root", config.display(), path.display())]
    Above { config: PathBuf, path: PathBuf, source: NormalizeError },
    #[error("`{}` states `rootDir` `{}`, which holds no `{}`, the folder the app's file must sit in", config.display(), root.display(), place.display())]
    Roots { config: PathBuf, root: PathBuf, place: PathBuf },
    #[error("the description holds a shape no generator reads")]
    Shape {
        #[from]
        source: serde_path_to_error::Error<serde_json::Error>,
    },
    #[error("field `{field}` of builder `{builder}` {fault}")]
    Field { builder: String, field: String, fault: Fault },
    #[error("builder `{builder}` {fault}")]
    Unbuilt { builder: String, fault: Unbuilt },
    #[error("module `{module}` declares builder `{builder}` twice")]
    Duplicate { module: String, builder: String },
    #[error("the description declares kind `{kind}`, and {fault}")]
    Kind { kind: String, fault: Unmade },
    #[error("name `{name}` {fault}")]
    Name { name: String, fault: Named },
    #[error("could not format the generated source of module `{module}`")]
    Format { module: String },
    #[error("key `{key}` takes the name `{name}` in C#, which its app's file declares a member by already")]
    Reserved { key: Key, name: String },
    /// A key of `needs` or a setting that no Rust identifier spells as a field, plain or raw, as `syn` parses one.
    #[error("key `{key}` spells no field of Rust, plain or raw")]
    Unspelled { key: Key, source: syn::Error },
    /// `genco`'s, where it refuses the tokens of an app's file as a stream it cannot format.
    #[error(transparent)]
    Unformatted(#[from] core::fmt::Error),
    #[error("`{}` names no project file, whose name the C# file takes its namespace from", project.display())]
    Unnamed { project: PathBuf },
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
    /// It is the identity of what the builder makes, and the builder does not take its name by position.
    #[display("is an identity, and the builder does not take it by position")]
    Unnamed,
    /// It is marked as the identity of what the builder makes, and its shape holds no kind.
    #[display("is marked as an identity, and its shape holds no kind")]
    Kindless,
    /// The builder takes it by position more than once.
    #[display("is taken by position more than once")]
    Duplicate,
    /// It is required, and follows a field the builder takes by position and may leave out, which no language writes before a required parameter.
    #[display("is required, and follows a field taken by position that may be left out")]
    Order,
    /// It is a map marked to print the key a field holds each of its values under, and no builder whose record holds it holds that field as a map, with no list
    /// or map between.
    #[display("is marked to print keys of a field, and no builder whose record holds it holds that field as a map")]
    Unkeyed,
    /// It is a map marked to print the keys of a field that two builders hold as maps of different values, so a writer's map takes no one type.
    #[display("is marked to print keys of a field that two builders hold as maps of different values")]
    Rekeyed,
    /// It is a map marked to have a reference attached to each of its values, and the builder whose record holds it cannot make that reference of its own
    /// identity and a key, tags what it makes, or may leave it out under a key Python names no field of a class by.
    #[display("is marked to attach a reference its builder cannot make of its own identity and a key, or cannot type")]
    Unattached,
    /// It is marked to take a builder of a named shape uncalled, and a word it holds is no word or tag of a builder of that shape.
    #[display("is marked to take a builder uncalled, and a word it holds no builder of that shape makes")]
    Uncalled,
    /// A language takes it as a parameter, and its key spells none there: a word that language reserves, or no identifier.
    #[display("is a parameter, and its key spells no parameter of some language")]
    Unspelled,
    /// A language takes it as a parameter under the name it gives another field, its options, or its kernel.
    #[display("is a parameter, and some language names it as it names another parameter or its kernel")]
    Collides,
}

/// Why a builder makes nothing a generator writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unbuilt {
    /// It makes a shape that is neither a record nor a word.
    #[display("makes a shape that is neither a record nor a word")]
    Shape,
    /// It makes a word and a record of one tag, and its record holds other than one field it takes by position of text, a count, a truth, or a word, and
    /// options after it that it may each leave out: a writer leaving them all out gets the word, and TypeScript tells options passed alone by `object`.
    #[display("makes a word and a record of one tag, and its record holds other than one plain field it takes by position and optional options after it")]
    Word,
    /// Its name is no JavaScript identifier, or a word strict JavaScript reserves.
    #[display("is named by no JavaScript identifier, or by a word strict JavaScript reserves")]
    Unspelled,
}

/// Why a kind of the description takes no identity a writer passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unmade {
    /// No builder makes a thing of that kind.
    #[display("no builder makes a thing of that kind")]
    Absent,
    /// Its builders make things of two shapes, hold the identity in two fields, or tag some things and leave others untagged.
    #[display("its builders disagree on the shape, the field, or the tag that holds its identity")]
    Split,
}

/// Why a name refers to no one thing a generator writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Named {
    /// A node refers to it, and the description names no shape by it.
    #[display("is referred to, and the description names no shape by it")]
    Unknown,
    /// It names two things one module of some language declares, or the root and a shape under `$defs`.
    #[display("names two things of one module")]
    Twice,
    /// It names a union holding itself with no record, list, or map between, which no language types.
    #[display("is a union holding itself with no record, list, or map between")]
    Cycle,
}
