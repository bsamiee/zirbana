//! Each base an app's image is built on, by its option types: `node`, `python`, `dotnet`, `rust`, and `files`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::{MapPreventDuplicates, serde_as};
use zirbana_types::{Command, Key, Object};

/// A project folder on a named base, which the engine builds by its package manager's own recipe.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    /// A package folder of a pnpm workspace.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "node", "module": "zirbana", "positional": ["folder"] } }))]
    Node(#[serde_as(deserialize_as = "Object<Package>")] Package),
    /// A project folder of a uv workspace.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "python", "module": "zirbana", "positional": ["folder"] } }))]
    Python(#[serde_as(deserialize_as = "Object<Package>")] Package),
    /// A .NET project file.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "dotnet", "module": "zirbana", "positional": ["project"] } }))]
    Dotnet(#[serde_as(deserialize_as = "Object<Dotnet>")] Dotnet),
    /// A crate folder of a Cargo workspace.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rust", "module": "zirbana", "positional": ["folder"] } }))]
    Rust(#[serde_as(deserialize_as = "Object<Crate>")] Crate),
}

/// A package or project folder of a Node or Python workspace, and how its build departs from its base's own.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Package {
    /// Folder, from the repository's root.
    pub folder: String,
    /// Argument list run after the install at the workspace root, in place of the base's own build.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    /// Folders kept between builds.
    #[serde(default)]
    pub cache: Vec<String>,
    /// Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<String, Key>,
}

/// A .NET project file, and how its build departs from `dotnet publish`.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dotnet {
    /// Project file, from the repository's root.
    pub project: String,
    /// Argument list run after the restore, in place of `dotnet publish`.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    /// Folders kept between builds.
    #[serde(default)]
    pub cache: Vec<String>,
    /// Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<String, Key>,
}

/// A crate folder and the binary its image runs, and how its build departs from building that binary.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Crate {
    /// Crate folder, from the repository's root.
    pub folder: String,
    /// Binary the image runs.
    pub bin: Option<String>,
    /// Argument list run after the fetch, in place of building the binary.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    /// Folders kept between builds.
    #[serde(default)]
    pub cache: Vec<String>,
    /// Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<String, Key>,
}

/// A folder of files a file server serves: one that needs no build, or the output folder of a base's build.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Files {
    /// Folder served, from the repository's root, or inside the output of `from`.
    pub folder: String,
    /// Base whose build writes the folder.
    pub from: Option<Base>,
}
