use core::iter;
use std::collections::BTreeSet;
use std::path::Path;

use itertools::Itertools;
use nodejs_semver::Version;

use crate::development::Reaction;
use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, in_repository, install_packages, join, join_within};
use crate::image::dockerfile::{BUILD_CONTEXT, Command, FileCopy, Instruction, Mount, Selection, Stage};
use crate::image::identity;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DEPENDENCIES: &str = "workspace";
pub(crate) const SOURCES: &str = "repo";

pub(crate) const PUBLIC: &str = "/public";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Release,
    Development(Reaction),
}

impl Purpose {
    pub(crate) const ALL: [Self; 3] = [Self::Release, Self::Development(Reaction::Restart), Self::Development(Reaction::Reload)];
}

// --- [TOOLCHAINS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub images: BaseImages,
    pub package_manager: Option<Version>,
    builder_packages: Option<Instruction>,
    runtime_packages: Option<Instruction>,
    mounts: Vec<Mount>,
}

impl Toolchain {
    pub(crate) fn new(application: &Application, images: BaseImages, package_manager: Option<Version>, downloads: &[&'static str]) -> Result<Self, EcosystemError> {
        let Application { packages, secrets, .. } = application;
        let installing = |packages: &BTreeSet<String>| install_packages(packages).map(|command| command.map(|command| Instruction::Run { command: Command::Shell(command), mounts: Vec::new() }));
        let (builder_packages, runtime_packages) = (installing(&packages.builder)?, installing(&packages.runtime)?);
        let release = package_manager.as_ref().map(ToString::to_string);
        let downloads = downloads.iter().map(|&target| Mount::Downloads { target, scope: identity(&(images.builder.digest.to_string(), &release, &packages.builder, target)) });
        let mounts = downloads.chain(secrets.iter().cloned().map(Mount::Secret)).collect();
        Ok(Self { images, package_manager, builder_packages, runtime_packages, mounts })
    }

    pub(crate) fn run(&self, command: String) -> Instruction { Instruction::Run { command: Command::Shell(command), mounts: self.mounts.clone() } }

    pub(crate) fn build(&self, application: &Application, root: &str, command: Command, outputs: &[&str]) -> Result<Vec<Instruction>, EcosystemError> {
        let Application { project, arguments, cache, packages, .. } = application;
        let folders = cache.iter().map(|path| Ok(in_repository(&join_within("", path)?))).chain(outputs.iter().map(|&target| Ok(target.to_owned())));
        let folders = folders.collect::<Result<BTreeSet<_>, EcosystemError>>()?;
        let toolchain = (self.images.builder.digest.to_string(), self.package_manager.as_ref().map(ToString::to_string), &packages.builder);
        let scope = |folder: &str| identity(&(project, root, &toolchain, command.to_string(), arguments, folder));
        let caches = folders.iter().enumerate().map(|(index, folder)| Mount::Output { argument: index.to_string(), scope: scope(folder) });
        let mounts = self.mounts.iter().cloned().chain(caches).collect();
        let public = arguments.keys().map(|name| Instruction::Argument { name: name.to_string(), default: None });
        let folders = folders.iter().enumerate().map(|(index, folder)| Instruction::Argument { name: index.to_string(), default: Some(folder.clone()) });
        Ok(public.chain(folders).chain([Instruction::Run { command, mounts }]).collect())
    }

    pub(crate) fn compile(&self, application: &Application, root: &str, command: Command, outputs: &[&str], affected: &str) -> Result<Vec<Instruction>, EcosystemError> {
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
        let words = match command {
            Command::Shell(line) => Vec::from(["sh", "-ec", &line].map(str::to_owned)),
            Command::Words(words) => words,
        };
        let script = ["sh", "-ec", SCRIPT, "sh", &in_repository(""), RECORD, affected].map(str::to_owned);
        self.build(application, root, Command::Words(script.into_iter().chain(words).collect()), &[outputs, &[RECORD]].concat())
    }
}

// --- [RECIPES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Program {
    Workspace,
    Output,
    Served,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recipe {
    pub(crate) program: Program,
    pub(crate) native: bool = false,
    pub(crate) workspace: Vec<Instruction>,
    pub(crate) installation: Vec<Instruction> = Vec::new(),
    pub(crate) build: Vec<Instruction>,
    pub(crate) package: Vec<Instruction> = Vec::new(),
    pub(crate) output: String,
    pub(crate) runtime: Vec<Instruction> = Vec::new(),
    pub(crate) copies: Vec<FileCopy>,
}

impl BuildInputs {
    pub(crate) fn serving(self, application: &Application, folder: Option<&Path>) -> Result<Self, EcosystemError> {
        let Some(folder) = folder else { return Ok(self) };
        let Self { toolchain, recipe, .. } = self;
        let runtime = match (&application.images, &toolchain.runtime_packages) {
            (Some(images), _) => &images.runtime,
            (None, None) => &IMAGES.static_web_server,
            (None, Some(_)) => return Err(EcosystemError::StaticPackages),
        };
        let images = BaseImages { runtime: runtime.clone(), ..toolchain.images };
        let served = FileCopy { from: "build".to_owned(), files: Selection::Whole(join(&recipe.output, &join_within("", folder)?)), to: PUBLIC.to_owned() };
        let recipe = Recipe { program: Program::Served, package: Vec::new(), runtime: Vec::new(), copies: vec![served], ..recipe };
        Ok(Self { toolchain: Toolchain { images, ..toolchain }, recipe, ..self })
    }

    pub(crate) fn release(&self, project: &str) -> String {
        let runtime = self.runtime_stage(project);
        let instructions = runtime.instructions.into_iter().chain(self.copies()).collect();
        dockerfile([self.workspace_stage(), self.build_stage(&self.recipe.package), Stage { instructions, ..runtime }])
    }

    pub(crate) fn installation(&self) -> String {
        let sources = Stage { name: "sources", base: "workspace".to_owned(), instructions: vec![context(SOURCES)], .. };
        let installation = Stage { name: "installation", base: "sources".to_owned(), instructions: self.recipe.installation.clone(), .. };
        dockerfile([self.workspace_stage(), sources, installation])
    }

    pub(crate) fn difference(&self) -> String { dockerfile([self.workspace_stage(), self.build_stage(&[])]) }

    pub(crate) fn output(&self) -> String {
        dockerfile([self.workspace_stage(), self.build_stage(&[]), Stage { name: "files", base: "scratch".to_owned(), instructions: self.copies().collect(), .. }])
    }

    pub(crate) fn base(&self, project: &str) -> String { dockerfile([self.runtime_stage(project)]) }

    pub(crate) fn development(&self, project: &str) -> String {
        let instructions = self.toolchain.runtime_packages.iter().chain(&self.recipe.runtime).cloned().chain([Instruction::Folder(project.to_owned())]).collect();
        dockerfile([self.workspace_stage(), Stage { name: "development", base: "workspace".to_owned(), instructions, .. }])
    }

    fn workspace_stage(&self) -> Stage {
        let arguments = [("TARGETPLATFORM", None), ("TARGETARCH", None), ("SOURCE_DATE_EPOCH", Some("315532800"))];
        let arguments = arguments.map(|(name, default)| Instruction::Argument { name: name.to_owned(), default: default.map(str::to_owned) });
        let instructions = arguments.into_iter().chain(self.toolchain.builder_packages.clone()).chain(self.recipe.workspace.iter().cloned()).collect();
        Stage { name: "workspace", base: self.toolchain.images.builder.reference.whole(), native: self.recipe.native, instructions }
    }

    fn build_stage(&self, package: &[Instruction]) -> Stage {
        let instructions = iter::once(context(SOURCES)).chain([self.recipe.installation.as_slice(), &self.recipe.build, package].concat()).collect();
        Stage { name: "build", base: "workspace".to_owned(), instructions, .. }
    }

    fn runtime_stage(&self, project: &str) -> Stage {
        let Recipe { program, runtime, .. } = &self.recipe;
        let folder = match program {
            Program::Workspace | Program::Output => Some(Instruction::Folder(project.to_owned())),
            Program::Served => None,
        };
        let instructions = self.toolchain.runtime_packages.iter().chain(runtime).cloned().chain(folder).collect();
        Stage { name: "runtime", base: self.toolchain.images.runtime.reference.whole(), instructions, .. }
    }

    fn copies(&self) -> impl Iterator<Item = Instruction> { self.recipe.copies.iter().cloned().map(Instruction::Copy) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn dockerfile(stages: impl IntoIterator<Item = Stage>) -> String { stages.into_iter().format("\n").to_string() }

pub(crate) fn dependencies() -> Instruction { context(DEPENDENCIES) }

fn context(folder: &str) -> Instruction { Instruction::Copy(FileCopy { from: BUILD_CONTEXT.to_owned(), files: Selection::Whole(format!("/{folder}")), to: in_repository("") }) }

pub(crate) fn file_server(folder: Option<&str>) -> String {
    let served = folder.map(|folder| Instruction::Copy(FileCopy { from: BUILD_CONTEXT.to_owned(), files: Selection::Whole(format!("/{folder}")), to: PUBLIC.to_owned() }));
    dockerfile([Stage { name: "runtime", base: IMAGES.static_web_server.reference.whole(), instructions: served.into_iter().collect(), .. }])
}
