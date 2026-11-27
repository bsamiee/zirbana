use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use hmac_sha256::Hash;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use serde_with::{MapPreventDuplicates, serde_as};
use zirbana_types::{Command, Key, Text, VariableName};

use self::closure::within;
use self::recipe::{copied, quoted, recipe, repo};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const REPO: &str = "repo";

pub const SOURCE: &str = "SOURCE";

pub const SOURCE_DATE_EPOCH: &str = "SOURCE_DATE_EPOCH";

const DEBIAN: &str = "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A project folder on a named base, which the engine builds by its package manager's own recipe.")]
#[serde(rename_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a pnpm workspace.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "node", "module": "zirbana", "positional": ["folder"] } }))]
    Node(Package),
    #[schemars(description = "A project folder of a uv workspace.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "python", "module": "zirbana", "positional": ["folder"] } }))]
    Python(Package),
    #[schemars(description = "A .NET project file.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "dotnet", "module": "zirbana", "positional": ["project"] } }))]
    Dotnet(Dotnet),
    #[schemars(description = "A crate folder of a Cargo workspace.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rust", "module": "zirbana", "positional": ["folder"] } }))]
    Rust(Crate),
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A package or project folder of a Node or Python workspace, and how its build departs from its base's own.")]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[schemars(description = "Folder, from the repository's root.")]
    #[serde_as(deserialize_as = "Text")]
    pub folder: String,
    #[schemars(description = "Argument list run after the install at the workspace root, in place of the base's own build.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<Command>,
    #[schemars(description = "Folders kept between builds, each from the repository's root.")]
    #[serde_as(deserialize_as = "Vec<Text>")]
    #[serde(default)]
    pub cache: Vec<String>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A .NET project file, and how its build departs from `dotnet publish`.")]
#[serde(deny_unknown_fields)]
pub struct Dotnet {
    #[schemars(description = "Project file, from the repository's root.")]
    #[serde_as(deserialize_as = "Text")]
    pub project: String,
    #[schemars(description = "Argument list run after the restore, in place of `dotnet publish`.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<Command>,
    #[schemars(description = "Folders kept between builds, each from the repository's root.")]
    #[serde_as(deserialize_as = "Vec<Text>")]
    #[serde(default)]
    pub cache: Vec<String>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A crate folder and the binary its image runs, and how its build departs from building that binary.")]
#[serde(deny_unknown_fields)]
pub struct Crate {
    #[schemars(description = "Crate folder, from the repository's root.")]
    #[serde_as(deserialize_as = "Text")]
    pub folder: String,
    #[schemars(description = "Binary the image runs.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub bin: Option<String>,
    #[schemars(description = "Argument list run after the fetch, in place of building the binary.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<Command>,
    #[schemars(description = "Folders kept between builds, each from the repository's root.")]
    #[serde_as(deserialize_as = "Vec<Text>")]
    #[serde(default)]
    pub cache: Vec<String>,
    #[schemars(description = "Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that \
        setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", extend("x-zirbana" = { "key": "settings" }))]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A folder of files a file server serves: one that needs no build, or the output folder of a base's build.")]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[schemars(description = "Folder served, from the repository's root, or inside the output of `from`.")]
    #[serde_as(deserialize_as = "Text")]
    pub folder: String,
    #[schemars(description = "Base whose build writes the folder.")]
    pub from: Option<Base>,
}

#[derive(Debug, Clone, Copy)]
pub enum Build<'build> {
    Base { base: &'build Base, closure: &'build Closure, file: (&'build str, &'build str), served: Option<&'build str> },
    Files { folder: &'build str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dockerfile {
    pub text: String,
    pub bases: BTreeSet<&'static str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn folder(base: &Base) -> Option<&Path> {
    match base {
        Base::Node(Package { folder, build: _, cache: _, env: _ })
        | Base::Python(Package { folder, build: _, cache: _, env: _ })
        | Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }) => Some(Path::new(folder)),
        Base::Dotnet(Dotnet { project: _, build: _, cache: _, env: _ }) => None,
    }
}

#[must_use]
pub fn dockerfile(image: &Build<'_>) -> Dockerfile {
    const FILE_SERVER: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";
    let stated = |path: &Path| path.components().filter(|part| *part != Component::CurDir).collect::<PathBuf>().display().to_string();
    let written = |path: &str, text: &str| {
        let longest = text.lines().filter_map(|line| line.strip_prefix("ZIRBANA")).filter(|rest| rest.bytes().all(|byte| byte == b'_')).map(|rest| rest.len() + 1).max();
        let delimiter = format!("ZIRBANA{}", "_".repeat(longest.unwrap_or(0)));
        let ending = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        format!("RUN install -D -m 0644 /dev/stdin {} <<'{delimiter}'\n{text}{ending}{delimiter}", quoted(path))
    };
    let assembled = |stage: Vec<String>, run: &str, last: String| {
        let lines = iter::once(format!("FROM scratch AS src\nARG {SOURCE}\nADD ${{{SOURCE}}} /")).chain(stage).chain([format!("FROM {run}"), last]).collect::<Vec<_>>();
        format!("{}\n", lines.join("\n"))
    };
    let (base, closure, (file, text), served) = match *image {
        Build::Files { folder } => {
            let text = assembled(Vec::new(), FILE_SERVER, copied("src", &stated(Path::new(folder)), "/public"));
            return Dockerfile { text, bases: BTreeSet::from([FILE_SERVER]) };
        }
        Build::Base { base, closure, file, served } => (base, closure, file, served),
    };
    let (path, own, cache, env) = match base {
        Base::Node(Package { folder, build, cache, env }) | Base::Python(Package { folder, build, cache, env }) | Base::Rust(Crate { folder, bin: _, build, cache, env }) =>
            (Path::new(folder), build, cache, env),
        Base::Dotnet(Dotnet { project, build, cache, env }) => (Path::new(project), build, cache, env),
    };
    let held = folder(base).or_else(|| path.parent()).unwrap_or_else(|| Path::new(""));
    let (images, workdir) = (&closure.images, repo(&closure.root));
    let recipe = recipe(base, images, &stated(held), &within(&stated(path), &closure.root), &workdir);
    let listed = |paths: &BTreeSet<String>| paths.iter().map(|entry| copied("src", entry, &repo(entry))).collect::<Vec<_>>();
    let sources = if own.is_some() { vec![copied("src", ".", &repo(""))] } else { listed(&closure.sources) };
    let mounts = recipe.mounts.iter().map(|mount| (*mount).to_owned()).chain(cache.iter().map(|cache| repo(&stated(Path::new(cache)))));
    let mounts = mounts.map(|mount| format!("--mount=type=cache,target={}", quoted(&mount)));
    let stubs = closure.stubs.iter().map(|stub| written(&repo(stub), ""));
    let command = own.as_ref().map(|own| Value::from(own.iter().map(String::as_str).collect::<Vec<_>>()).to_string()).or(recipe.build);
    let (run, last) = match served {
        Some(served) => (FILE_SERVER, copied("build", &stated(Path::new(&format!("{}/{served}", recipe.output))), "/public")),
        None => (images.run, recipe.run),
    };
    let stage = iter::once(format!("FROM {}{} AS build", recipe.platform, images.build))
        .chain(recipe.prelude)
        .chain([format!("WORKDIR {workdir}")])
        .chain(listed(&closure.files))
        .chain(recipe.fetch)
        .chain(listed(&closure.manifests))
        .chain(stubs)
        .chain(recipe.install)
        .chain(sources)
        .chain([written(&repo(&stated(Path::new(file))), text)])
        .chain(env.keys().map(|name| format!("ARG {name}")))
        .chain(command.map(|command| iter::once("RUN".to_owned()).chain(mounts).chain([command]).collect::<Vec<_>>().join(" ")))
        .chain(recipe.package.filter(|_| served.is_none()));
    Dockerfile { text: assembled(stage.collect(), run, last), bases: BTreeSet::from([images.build, run]) }
}

#[must_use]
#[expect(clippy::expect_used, reason = "RFC 8785 bytes of text alone under keys a map holds once: `serde_jcs` refuses only a number it cannot write and a repeated key")]
pub fn rebuild(dockerfile: &str, env: &BTreeMap<String, String>, trees: &BTreeMap<String, String>) -> String {
    let hashed = serde_json::json!({ "dockerfile": dockerfile, "env": env, "trees": trees });
    hex::encode(Hash::hash(&serde_jcs::to_vec(&hashed).expect("a rebuild's hash over text alone")))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod closure;
mod dotnet;
mod node;
mod python;
mod recipe;
mod rust;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use closure::{Closure, ClosureError, Evaluation, Images, closure, reading};
pub use dotnet::Roll;
