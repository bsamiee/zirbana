use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use hmac_sha256::Hash;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use serde_with::{MapPreventDuplicates, serde_as};
use zirbana_types::{Command, Key, Object};

mod closure;
mod dotnet;
mod node;
mod python;
mod recipe;
mod rust;

pub use closure::{Closure, ClosureError, Evaluation, Images, closure};
pub use dotnet::Roll;
use recipe::{recipe, repo};

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A project folder on a named base, which the engine builds by its package manager's own recipe.")]
#[serde(rename_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a pnpm workspace.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "node", "module": "zirbana", "positional": ["folder"] } }))]
    Node(#[serde_as(deserialize_as = "Object<Package>")] Package),
    #[schemars(description = "A project folder of a uv workspace.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "python", "module": "zirbana", "positional": ["folder"] } }))]
    Python(#[serde_as(deserialize_as = "Object<Package>")] Package),
    #[schemars(description = "A .NET project file.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "dotnet", "module": "zirbana", "positional": ["project"] } }))]
    Dotnet(#[serde_as(deserialize_as = "Object<Dotnet>")] Dotnet),
    #[schemars(description = "A crate folder of a Cargo workspace.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rust", "module": "zirbana", "positional": ["folder"] } }))]
    Rust(#[serde_as(deserialize_as = "Object<Crate>")] Crate),
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A package or project folder of a Node or Python workspace, and how its build departs from its base's own.")]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[schemars(description = "Folder, from the repository's root.")]
    pub folder: String,
    #[schemars(description = "Argument list run after the install at the workspace root, in place of the base's own build.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    #[schemars(description = "Folders kept between builds.")]
    #[serde(default)]
    pub cache: Vec<String>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<String, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A .NET project file, and how its build departs from `dotnet publish`.")]
#[serde(deny_unknown_fields)]
pub struct Dotnet {
    #[schemars(description = "Project file, from the repository's root.")]
    pub project: String,
    #[schemars(description = "Argument list run after the restore, in place of `dotnet publish`.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    #[schemars(description = "Folders kept between builds.")]
    #[serde(default)]
    pub cache: Vec<String>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<String, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A crate folder and the binary its image runs, and how its build departs from building that binary.")]
#[serde(deny_unknown_fields)]
pub struct Crate {
    #[schemars(description = "Crate folder, from the repository's root.")]
    pub folder: String,
    #[schemars(description = "Binary the image runs.")]
    pub bin: Option<String>,
    #[schemars(description = "Argument list run after the fetch, in place of building the binary.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    #[schemars(description = "Folders kept between builds.")]
    #[serde(default)]
    pub cache: Vec<String>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<String, Key>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A folder of files a file server serves: one that needs no build, or the output folder of a base's build.")]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[schemars(description = "Folder served, from the repository's root, or inside the output of `from`.")]
    pub folder: String,
    #[schemars(description = "Base whose build writes the folder.")]
    pub from: Option<Base>,
}

#[derive(Debug, Clone, Copy)]
pub enum Build<'build> {
    Base { base: &'build Base, closure: &'build Closure, file: (&'build str, &'build str), served: Option<&'build str> },
    Files { folder: &'build str },
}

const FILE_SERVER: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";

#[must_use]
pub fn bases(image: &Build<'_>) -> BTreeSet<&'static str> {
    match *image {
        Build::Files { folder: _ } => BTreeSet::from([FILE_SERVER]),
        Build::Base { base: _, closure, file: _, served } => BTreeSet::from([closure.images.build, served.map_or(closure.images.run, |_| FILE_SERVER)]),
    }
}

#[must_use]
pub fn dockerfile(image: &Build<'_>) -> String {
    const SOURCE: &str = "FROM scratch AS src\nARG SOURCE\nADD ${SOURCE} /";
    let stated = |path: &str| Path::new(path).components().filter(|part| *part != Component::CurDir).collect::<PathBuf>().display().to_string();
    let copied = |stage: &str, from: &str, to: &str| format!("COPY --from={stage} [{}, {}]", Value::from(if from.is_empty() { "." } else { from }), Value::from(to));
    let written = |path: &str, text: &str| {
        let longest = text.lines().filter_map(|line| line.strip_prefix("ZIRBANA")).filter(|rest| rest.bytes().all(|byte| byte == b'_')).map(|rest| rest.len() + 1).max();
        let delimiter = format!("ZIRBANA{}", "_".repeat(longest.unwrap_or(0)));
        format!("COPY <<'{delimiter}' {path}\n{text}{}{delimiter}", if text.is_empty() || text.ends_with('\n') { "" } else { "\n" })
    };
    let (base, closure, (file, text), served) = match *image {
        Build::Files { folder } => return format!("{SOURCE}\nFROM {FILE_SERVER}\n{}\n", copied("src", &stated(folder), "/public")),
        Build::Base { base, closure, file, served } => (base, closure, file, served),
    };
    let (named, own, cache, env) = match base {
        Base::Node(Package { folder, build, cache, env }) | Base::Python(Package { folder, build, cache, env }) | Base::Rust(Crate { folder, bin: _, build, cache, env }) =>
            (stated(folder), build, cache, env),
        Base::Dotnet(Dotnet { project, build, cache, env }) => (stated(project), build, cache, env),
    };
    let images = &closure.images;
    let app = Path::new(&named).components().skip(Path::new(&closure.root).components().count()).collect::<PathBuf>().display().to_string();
    let folder = match base {
        Base::Dotnet(_) => Path::new(&named).parent().unwrap_or_else(|| Path::new("")).display().to_string(),
        Base::Node(_) | Base::Python(_) | Base::Rust(_) => named,
    };
    let workdir = repo(&closure.root);
    let recipe = recipe(base, images, &folder, &app, &workdir);
    let listed = |paths: &BTreeSet<String>| paths.iter().map(|path| copied("src", path, &repo(path))).collect::<Vec<_>>();
    let stubs = closure.stubs.iter().map(|stub| written(&repo(stub), ""));
    let sources = if own.is_some() { vec![copied("src", ".", "/repo")] } else { listed(&closure.sources) };
    let mounts = recipe.mounts.iter().map(|mount| (*mount).to_owned()).chain(cache.iter().map(|cache| repo(&stated(cache))));
    let mounts = mounts.map(|mount| format!("--mount=type=cache,target={mount}"));
    let command = own.as_ref().map(|own| Value::from(own.iter().map(String::as_str).collect::<Vec<_>>()).to_string()).or(recipe.build);
    let stage = iter::once(format!("FROM {}{} AS build", recipe.platform, images.build))
        .chain(recipe.prelude)
        .chain([format!("WORKDIR {workdir}")])
        .chain(listed(&closure.files))
        .chain(recipe.fetch.map(str::to_owned))
        .chain(listed(&closure.manifests))
        .chain(stubs)
        .chain(recipe.install)
        .chain(sources)
        .chain([written(&repo(&stated(file)), text)])
        .chain(env.keys().map(|name| format!("ARG {name}")))
        .chain(command.map(|command| iter::once("RUN".to_owned()).chain(mounts).chain([command]).collect::<Vec<_>>().join(" ")))
        .chain(recipe.package.filter(|_| served.is_none()));
    let last = served.map_or_else(|| format!("FROM {}\n{}", images.run, recipe.run), |served| format!("FROM {FILE_SERVER}\n{}", copied("build", &format!("{}/{served}", recipe.output), "/public")));
    let lines = iter::once(SOURCE.to_owned()).chain(stage).chain([last]).collect::<Vec<_>>();
    format!("{}\n", lines.join("\n"))
}

pub fn rebuild(dockerfile: &str, env: &BTreeMap<String, String>, trees: &BTreeMap<String, String>) -> Result<String, serde_json::Error> {
    let hashed = serde_json::json!({ "dockerfile": dockerfile, "env": env, "trees": trees });
    serde_jcs::to_vec(&hashed).map(|bytes| hex::encode(Hash::hash(&bytes)))
}
