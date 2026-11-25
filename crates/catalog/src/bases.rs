//! Each base an app's image is built on, by its option types: `node`, `python`, `dotnet`, `rust`, and `files`, with the images each pins, the
//! closure of an app in its workspace, the Dockerfile the engine generates for it, and the hash that decides its rebuild.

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

/// What an image is built from, as a source value names it (DESIGN 09.1).
#[derive(Debug, Clone, Copy)]
pub enum Build<'build> {
    /// A project folder on its base with the paths its closure reads, the app's own file of decision 344 as its path and text, and under a
    /// `files` source the folder of its build's output a file server serves.
    Base { base: &'build Base, closure: &'build Closure, file: (&'build str, &'build str), served: Option<&'build str> },
    /// A folder that needs no build, which a file server serves as it is.
    Files { folder: &'build str },
}

/// The file server's image, by digest, which serves a `files` source: static-web-server on GHCR (decision 524).
const FILE_SERVER: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";

/// Each image the stages of `image`'s Dockerfile run on, by digest, which a build pulls first where its daemon holds none, since a solve
/// with no session pulls no base (DESIGN 09.1).
#[must_use]
pub fn bases(image: &Build<'_>) -> BTreeSet<&'static str> {
    match *image {
        Build::Files { folder: _ } => BTreeSet::from([FILE_SERVER]),
        Build::Base { base: _, closure, file: _, served } => BTreeSet::from([closure.images.build, served.map_or(closure.images.run, |_| FILE_SERVER)]),
    }
}

/// The multi-stage Dockerfile of an image, which the engine holds in memory alone (DESIGN 09.1).
///
/// A `src` stage fetches the snapshot by Git. The build stage, on the closure's images, then copies the root files, installs from the
/// manifests with a stub for each target of a member it copies no source of, copies the closure's sources or, where the app states `build`,
/// the whole snapshot, writes the app's file into its tree (decision 350), and builds. A final stage holds what the base's packaging rule
/// keeps, or the folder a file server serves.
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
    // The folder or project from the workspace's root, which the closure reading placed at or below it.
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

/// The rebuild hash of an image, which its label `zirbana.build` holds (DESIGN 09.2).
///
/// It is the SHA-256 of the canonical bytes of its generated Dockerfile, which names each base pin by digest, the values of the variables its
/// build reads, and the tree id of each of its app's paths.
///
/// # Errors
/// The canonicalizer's, which refuses none of these strings.
pub fn rebuild(dockerfile: &str, env: &BTreeMap<String, String>, trees: &BTreeMap<String, String>) -> Result<String, serde_json::Error> {
    let hashed = serde_json::json!({ "dockerfile": dockerfile, "env": env, "trees": trees });
    serde_jcs::to_vec(&hashed).map(|bytes| hex::encode(Hash::hash(&bytes)))
}
