use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::{MapPreventDuplicates, TryFromInto, serde_as};

use crate::{Folder, Key, Role, Text, VariableName};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SOURCE: &str = "SOURCE";

pub const SOURCE_DATE_EPOCH: &str = "SOURCE_DATE_EPOCH";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A project folder on a named base, which the engine builds by its package manager's own recipe.")]
#[serde(rename_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a pnpm workspace.")]
    #[schemars(transform = Role::Builder { name: "node", module: "zirbana", positional: vec!["folder"] })]
    Node(Package),
    #[schemars(description = "A project folder of a uv workspace.")]
    #[schemars(transform = Role::Builder { name: "python", module: "zirbana", positional: vec!["folder"] })]
    Python(Package),
    #[schemars(description = "A .NET project file.")]
    #[schemars(transform = Role::Builder { name: "dotnet", module: "zirbana", positional: vec!["project"] })]
    Dotnet(Dotnet),
    #[schemars(description = "A crate folder of a Cargo workspace.")]
    #[schemars(transform = Role::Builder { name: "rust", module: "zirbana", positional: vec!["folder"] })]
    Rust(Crate),
}

impl Base {
    #[must_use]
    #[expect(clippy::expect_used, reason = "A folder's parent holds a subset of its normal components, all a folder admits")]
    pub fn folder(&self) -> Folder {
        match self {
            Self::Node(Package { folder, build: _, cache: _, env: _ })
            | Self::Python(Package { folder, build: _, cache: _, env: _ })
            | Self::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }) => folder.clone(),
            Self::Dotnet(Dotnet { project, build: _, cache: _, env: _ }) => match project.parent() {
                Some(parent) => Folder::try_new(parent.to_path_buf()).expect("a project file's folder"),
                None => project.clone(),
            },
        }
    }
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A package or project folder of a Node or Python workspace, and how its build departs from its base's own.")]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[schemars(description = "Folder, from the repository's root.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Argument list run after the install at the workspace root, in place of the base's own build.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Folders kept between builds, each from the repository's root.")]
    #[serde_as(deserialize_as = "Vec<TryFromInto<PathBuf>>")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", transform = Role::Key { field: "settings", tag: None })]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A .NET project file, and how its build departs from `dotnet publish`.")]
#[serde(deny_unknown_fields)]
pub struct Dotnet {
    #[schemars(description = "Project file, from the repository's root.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub project: Folder,
    #[schemars(description = "Argument list run after the restore, in place of `dotnet publish`.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Folders kept between builds, each from the repository's root.")]
    #[serde_as(deserialize_as = "Vec<TryFromInto<PathBuf>>")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", transform = Role::Key { field: "settings", tag: None })]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A crate folder and the binary its image runs, and how its build departs from building that binary.")]
#[serde(deny_unknown_fields)]
pub struct Crate {
    #[schemars(description = "Crate folder, from the repository's root.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Binary the image runs.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub bin: Option<String>,
    #[schemars(description = "Argument list run after the fetch, in place of building the binary.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Folders kept between builds, each from the repository's root.")]
    #[serde_as(deserialize_as = "Vec<TryFromInto<PathBuf>>")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", transform = Role::Key { field: "settings", tag: None })]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A folder of files a file server serves: one that needs no build, or the output folder of a base's build.")]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[schemars(description = "Folder served, from the repository's root, or inside the output of `from`.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Base whose build writes the folder.")]
    pub from: Option<Base>,
}
