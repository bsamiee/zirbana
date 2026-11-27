use std::io;
use std::path::{NormalizeError, PathBuf};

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
    #[error(transparent)]
    Unformatted(#[from] core::fmt::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Fault {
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
    #[display("is required, and follows a field taken by position that may be left out")]
    Order,
    #[display("is marked to print keys of a field, and no builder whose record holds it holds that field as a map")]
    Unkeyed,
    #[display("is marked to print keys of a field that two builders hold as maps of different values")]
    Rekeyed,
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
pub enum Unbuilt {
    #[display("makes a shape that is neither a record nor a word")]
    Shape,
    #[display("makes a word and a record of one tag, and its record holds other than one plain field it takes by position and optional options after it")]
    Word,
    #[display("is named by no JavaScript identifier, or by a word strict JavaScript reserves")]
    Unspelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unmade {
    #[display("no builder makes a thing of that kind")]
    Absent,
    #[display("its builders disagree on the shape, the field, or the tag that holds its identity")]
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Named {
    #[display("is referred to, and the description names no shape by it")]
    Unknown,
    #[display("names two things of one module")]
    Twice,
    #[display("is a union holding itself with no record, list, or map between")]
    Cycle,
}
