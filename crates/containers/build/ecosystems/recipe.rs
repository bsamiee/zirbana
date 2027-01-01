use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nodejs_semver::Version;
use oci_spec::image::Digest;
use serde::Serialize;
use zirbana_registry::PinnedImage;

use crate::dockerfile::{Files, Instruction, identity, stage};
use crate::ecosystems::{Application, EcosystemError, IMAGES, Project, Stages, in_repository, install_packages, join_within};
use crate::variables::{VariableName, arguments, secrets};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DEPENDENCIES: &str = "dependencies";
pub(crate) const SOURCES: &str = "sources";
pub(crate) const INSTALLATION: &str = "installation.tar";
pub(crate) const PUBLIC: &str = "/public";

const WORKSPACE: &str = "workspace";
const BUILD: &str = "build";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PURPOSES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Purpose {
    Release,
    Development(Reaction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Reaction {
    Restart,
    Reload,
}

// --- [STEPS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inputs {
    pub paths: BTreeSet<String> = BTreeSet::new(),
    pub omitted: BTreeSet<String> = BTreeSet::new(),
    pub texts: BTreeMap<String, Vec<u8>> = BTreeMap::new(),
}

impl Inputs {
    pub fn select<'path>(&self, files: impl IntoIterator<Item = &'path Path>) -> BTreeSet<PathBuf> {
        let divided = self.omitted.iter().flat_map(|at| Path::new(at).ancestors().skip(1)).collect::<BTreeSet<_>>();
        let is_in = |named: &BTreeSet<String>, at: &Path| at.to_str().is_some_and(|at| named.contains(at));
        let largest_part = |path: &Path| {
            let nearest = path.ancestors().find(|at| is_in(&self.paths, at) || is_in(&self.omitted, at)).filter(|at| is_in(&self.paths, at))?;
            path.ancestors().take_while(|at| at.starts_with(nearest) && !divided.contains(at)).last().map(Path::to_owned)
        };
        files.into_iter().filter_map(largest_part).chain(self.paths.iter().map(Path::new).filter_map(largest_part)).collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Step {
    pub inputs: Inputs = Inputs { .. },
    pub(crate) instructions: Vec<Instruction> = Vec::new(),
}

// --- [TOOLCHAINS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub images: Stages<PinnedImage>,
    pub package_manager: Option<Version>,
    runtime_packages: Option<Instruction>,
    setup: Vec<Instruction>,
    arguments: BTreeMap<VariableName, String>,
    caches: BTreeMap<String, Option<&'static str>>,
    mounts: String,
    scope: Digest,
}

impl Toolchain {
    pub(super) fn new(project: &Project<'_>, [builder, runtime]: [&PinnedImage; 2], package_manager: Option<Version>, downloads: &[&'static str]) -> Result<Self, EcosystemError> {
        let Project { application: Application { project: name, variables, cache, packages, .. }, root, .. } = project;
        let installing = |packages: &BTreeSet<String>| install_packages(packages).map(|command| command.map(|command| Instruction::run("", &shell(&command))));
        let tools = (builder.digest.to_string(), package_manager.as_ref().map(ToString::to_string), &packages.builder);
        let automatic = [("TARGETPLATFORM", None), ("TARGETARCH", None), ("SOURCE_DATE_EPOCH", Some("315532800"))].map(|(name, default)| Instruction::argument(name, default));
        let downloads = downloads.iter().map(|target| format!("--mount=type=cache,target={target},id={}-$TARGETPLATFORM,sharing=shared ", identity(&(&tools, target)).digest()));
        let secrets = secrets(variables).map(|name| format!("--mount=type=secret,id={name},env={name},required=true "));
        Ok(Self {
            images: Stages { builder: builder.clone(), runtime: runtime.clone() },
            package_manager,
            runtime_packages: installing(&packages.runtime)?,
            setup: automatic.into_iter().chain(installing(&packages.builder)?).chain([Instruction::folder(&in_repository(root))]).collect(),
            arguments: arguments(variables).map(|(name, value)| (name.clone(), value.to_owned())).collect(),
            caches: cache.iter().map(|path| Ok((in_repository(&join_within("", path)?), None))).collect::<Result<_, EcosystemError>>()?,
            mounts: downloads.chain(secrets).collect(),
            scope: identity(&(name, root, &tools)),
        })
    }

    pub(super) fn with(&self, arguments: BTreeMap<VariableName, String>, caches: BTreeMap<String, Option<&'static str>>) -> Self { Self { arguments, caches, ..self.clone() } }
    pub(super) fn run(&self, line: &str) -> Instruction { Instruction::run(&self.mounts, &shell(line)) }

    pub(super) fn build(&self, command: &[String]) -> Vec<Instruction> {
        let Self { arguments, caches: folders, .. } = self;
        let caches = folders.iter().enumerate().map(|(index, (folder, base))| {
            let (scope, base) = (identity(&(self.scope.digest(), command, arguments, folder)), base.map_or_default(|base| format!(",from={WORKSPACE},source={base}")));
            format!("--mount=type=cache,target=${index},id={}-$TARGETPLATFORM,sharing=locked{base} ", scope.digest())
        });
        let public = arguments.keys().map(|name| Instruction::argument(name.as_ref(), None));
        let places = folders.keys().enumerate().map(|(index, folder)| Instruction::argument(&index.to_string(), Some(folder)));
        public.chain(places).chain([Instruction::run(&format!("{}{}", self.mounts, caches.format("")), command)]).collect()
    }

    pub(super) fn compile(&self, command: impl IntoIterator<Item = String>, outputs: impl IntoIterator<Item = (String, Option<&'static str>)>, affected: &str) -> Vec<Instruction> {
        const RECORD: &str = "/var/cache/sources";
        const SCRIPT: &str = r#"export repository=$1
record=$2/digests affected=$3
shift 3
touch "$record"
find "$repository" -xdev ! -type d -exec sha256sum {} + 2> /dev/null | sort > /tmp/sources
comm -12 "$record" /tmp/sources > /tmp/unchanged
comm -3 "$record" /tmp/sources | sed 's|^[^/]*||' | sort -u > /tmp/changed
cp /tmp/unchanged "$record"
{ cat /tmp/changed; sh -c "$affected"; } | tr '\n' '\0' | xargs -0r touch -c
"$@"
cp /tmp/sources "$record""#;
        let script = shell(SCRIPT).into_iter().chain(["sh", &in_repository(""), RECORD, affected].map(str::to_owned));
        let caches = self.caches.clone().into_iter().chain(outputs).chain([(RECORD.to_owned(), None)]).collect();
        self.with(self.arguments.clone(), caches).build(&script.chain(command).collect::<Vec<_>>())
    }
}

// --- [RECIPES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub(crate) setup: Vec<Instruction>,
    pub dependencies: Step,
    pub installation: Step = Step { .. },
    pub build: Step,
    pub(crate) packaging: Vec<Instruction> = Vec::new(),
    pub toolchain: Toolchain,
    pub(crate) native: bool = false,
    pub(crate) environment: Vec<Instruction> = Vec::new(),
    pub(crate) output: Option<&'static str> = None,
    pub(crate) files: Option<Vec<Instruction>> = None,
}

impl Recipe {
    pub(crate) fn release(&self) -> String {
        let sources = context(SOURCES);
        let steps = iter::once(&sources).chain(&self.installation.instructions).chain(&self.build.instructions).chain(&self.packaging);
        [self.workspace(), stage(BUILD, WORKSPACE, steps), self.program(self.files.as_deref().unwrap_or_default())].concat()
    }

    pub(crate) fn environment(&self) -> String { self.files.is_none().then(|| self.workspace()).into_iter().chain([self.program(&[])]).collect() }

    pub(crate) fn installation(&self) -> Option<(String, Files<'static>)> {
        let stages = || [self.workspace(), stage(SOURCES, WORKSPACE, &[context(SOURCES)]), stage("installation", SOURCES, &self.installation.instructions)];
        (!self.installation.instructions.is_empty()).then(|| (stages().concat(), Files::Difference { from: SOURCES, to: "installation" }))
    }

    pub(crate) fn revision(&self) -> Option<(String, Files<'static>)> {
        let installed = (!self.installation.instructions.is_empty()).then(|| Instruction::archive(INSTALLATION));
        let build = stage(BUILD, WORKSPACE, installed.iter().chain([&context(SOURCES)]).chain(&self.build.instructions));
        match &self.files {
            None if self.build.instructions.is_empty() => None,
            None => Some(([self.workspace(), build].concat(), Files::Difference { from: WORKSPACE, to: BUILD })),
            Some(files) => Some(([self.workspace(), build, stage("files", "scratch", files)].concat(), Files::Stage)),
        }
    }

    fn workspace(&self) -> String {
        let Self { toolchain, setup, dependencies, native, .. } = self;
        let platform = if *native { "--platform=$BUILDPLATFORM " } else { "" };
        stage(WORKSPACE, &format!("{platform}{}", toolchain.images.builder.reference.whole()), toolchain.setup.iter().chain(setup).chain([&context(DEPENDENCIES)]).chain(&dependencies.instructions))
    }

    fn program(&self, files: &[Instruction]) -> String {
        let base = self.files.as_ref().map_or_else(|| WORKSPACE.to_owned(), |_| self.toolchain.images.runtime.reference.whole());
        stage("program", &base, self.toolchain.runtime_packages.iter().chain(&self.environment).chain(files))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn file_server(folder: &str) -> String { stage("program", &IMAGES.static_web_server.reference.whole(), &[Instruction::copy(None, &format!("/{folder}"), PUBLIC)]) }

pub(super) fn shell(line: &str) -> Vec<String> { ["sh", "-ec", line].map(str::to_owned).into() }
pub(super) fn from_build(folder: &str, to: &str) -> Instruction { Instruction::copy(Some(BUILD), folder, to) }

pub(super) fn folders_from_build(folders: &BTreeSet<String>) -> Instruction {
    let root = in_repository("");
    let is_outermost = |path: &&String| !Path::new(path).ancestors().skip(1).filter_map(Path::to_str).any(|around| folders.contains(around));
    if folders.contains("") { from_build(&root, &root) } else { Instruction::copy_parts(Some(BUILD), &root, folders.iter().filter(is_outermost), &root) }
}

fn context(folder: &str) -> Instruction { Instruction::copy(None, &format!("/{folder}"), &in_repository("")) }
