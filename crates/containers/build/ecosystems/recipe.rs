use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nodejs_semver::Version;
use oci_spec::image::Digest;
use zirbana_registry::PinnedImage;

use crate::dockerfile::{BUILD_CONTEXT, Command, FileCopy, Files, Instruction, Mount, Origin, Selection, Sharing, Stage, identity};
use crate::ecosystems::{Application, BaseImages, EcosystemError, IMAGES, Project, in_repository, install_packages, join, join_within};
use crate::variables::VariableName;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DEPENDENCIES: &str = "dependencies";
pub(crate) const SOURCES: &str = "sources";
pub(crate) const INSTALLATION: &str = "installation.tar";
pub(crate) const PUBLIC: &str = "/public";

pub(super) const WORKSPACE: &str = "workspace";
const BUILD: &str = "build";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Release,
    Development(Reaction),
}

impl Purpose {
    pub(crate) const ALL: [Self; 3] = [Self::Release, Self::Development(Reaction::Restart), Self::Development(Reaction::Reload)];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
    pub(super) fn with(self, folders: &BTreeSet<String>) -> Self {
        let Self { paths, omitted, texts } = self;
        let omitted = omitted.into_iter().filter(|at| !folders.iter().any(|folder| Path::new(at).starts_with(folder))).collect();
        Self { paths: &paths | folders, omitted, texts }
    }

    pub(super) fn without<'member>(self, members: impl IntoIterator<Item = &'member str>) -> Self {
        let is_nested = |at: &&str| !self.paths.contains(*at) && Path::new(at).ancestors().skip(1).filter_map(Path::to_str).any(|folder| self.paths.contains(folder));
        let omitted = members.into_iter().filter(is_nested).map(str::to_owned).collect();
        Self { omitted, ..self }
    }

    #[must_use]
    pub fn select<'path>(&self, files: impl IntoIterator<Item = &'path Path>) -> BTreeSet<PathBuf> {
        let divided = self.omitted.iter().flat_map(|at| Path::new(at).ancestors().skip(1)).collect::<BTreeSet<_>>();
        let is_in = |named: &BTreeSet<String>, at: &Path| at.to_str().is_some_and(|at| named.contains(at));
        let largest_part = |path: &Path| {
            let nearest = path.ancestors().find(|at| is_in(&self.paths, at) || is_in(&self.omitted, at)).filter(|at| is_in(&self.paths, at))?;
            path.ancestors().take_while(|at| at.starts_with(nearest) && !divided.contains(at)).last().map(Path::to_owned)
        };
        let files = (!divided.is_empty()).then_some(files).into_iter().flatten();
        files.filter_map(largest_part).chain(self.paths.iter().map(Path::new).filter_map(largest_part)).collect()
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
    pub images: BaseImages,
    pub package_manager: Option<Version>,
    builder_packages: Option<Instruction>,
    runtime_packages: Option<Instruction>,
    root: String,
    arguments: BTreeMap<VariableName, String>,
    caches: BTreeMap<String, Option<Origin>>,
    mounts: Vec<Mount>,
    scope: Digest,
}

impl Toolchain {
    pub(super) fn new(
        application: &Application,
        project: &Project<'_>,
        [builder, runtime]: [&PinnedImage; 2],
        package_manager: Option<Version>,
        downloads: &[&'static str],
    ) -> Result<Self, EcosystemError> {
        let Application { project: name, arguments, cache, packages, secrets, .. } = application;
        let installing = |packages: &BTreeSet<String>| install_packages(packages).map(|command| command.map(|command| Instruction::Run { command: Command::Shell(command), mounts: Vec::new() }));
        let tools = (builder.digest.to_string(), package_manager.as_ref().map(ToString::to_string), &packages.builder);
        let downloads = downloads.iter().map(|&target| Mount::Cache { target: target.to_owned(), scope: identity(&(&tools, target)), sharing: Sharing::Shared, origin: None });
        Ok(Self {
            images: BaseImages { builder: builder.clone(), runtime: runtime.clone() },
            package_manager,
            builder_packages: installing(&packages.builder)?,
            runtime_packages: installing(&packages.runtime)?,
            root: in_repository(&project.root),
            arguments: arguments.clone(),
            caches: cache.iter().map(|path| Ok((in_repository(&join_within("", path)?), None))).collect::<Result<_, EcosystemError>>()?,
            mounts: downloads.chain(secrets.iter().cloned().map(Mount::Secret)).collect(),
            scope: identity(&(name, &project.root, &tools)),
        })
    }

    pub(super) fn run(&self, command: String) -> Instruction { Instruction::Run { command: Command::Shell(command), mounts: self.mounts.clone() } }

    pub(super) fn run_with_caches(&self, command: Command, arguments: &BTreeMap<VariableName, String>, caches: impl IntoIterator<Item = (String, Option<Origin>)>) -> Vec<Instruction> {
        let scope = |folder: &str| identity(&(self.scope.digest(), command.to_string(), arguments, folder));
        let folders = caches.into_iter().collect::<BTreeMap<_, _>>();
        let caches = folders.iter().enumerate().map(|(index, (folder, origin))| Mount::Cache { target: format!("${index}"), scope: scope(folder), sharing: Sharing::Locked, origin: *origin });
        let mounts = self.mounts.iter().cloned().chain(caches).collect();
        let public = arguments.keys().map(|name| Instruction::Argument { name: name.to_string(), default: None });
        let places = folders.into_keys().enumerate().map(|(index, folder)| Instruction::Argument { name: index.to_string(), default: Some(folder) });
        public.chain(places).chain([Instruction::Run { command, mounts }]).collect()
    }

    pub(super) fn build(&self, command: Command) -> Vec<Instruction> { self.run_with_caches(command, &self.arguments, self.caches.clone()) }

    pub(super) fn compile(&self, command: Command, outputs: impl IntoIterator<Item = (String, Option<Origin>)>, affected: &str) -> Vec<Instruction> {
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
        let caches = self.caches.clone().into_iter().chain(outputs).chain([(RECORD.to_owned(), None)]);
        self.run_with_caches(Command::Words(script.into_iter().chain(words).collect()), &self.arguments, caches)
    }
}

// --- [RECIPES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Program {
    Workspace { environment: Vec<Instruction> },
    Runtime { packaging: Vec<Instruction> = Vec::new(), environment: Vec<Instruction>, files: Vec<FileCopy> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub(crate) setup: Vec<Instruction> = Vec::new(),
    pub dependencies: Step,
    pub installation: Step = Step { .. },
    pub build: Step,
    pub toolchain: Toolchain,
    pub(crate) native: bool = false,
    pub(crate) folder: Option<String>,
    pub(crate) output: String,
    pub(crate) program: Program,
}

impl Recipe {
    pub(crate) fn serving(self, application: &Application, folder: Option<&Path>) -> Result<Self, EcosystemError> {
        let Some(folder) = folder else { return Ok(self) };
        let runtime = match (&application.images, &self.toolchain.runtime_packages) {
            (Some(images), _) => images.runtime.clone(),
            (None, None) => IMAGES.static_web_server.clone(),
            (None, Some(_)) => return Err(EcosystemError::StaticPackages),
        };
        let served = from_build(Selection::Whole(join(&self.output, &join_within("", folder)?)), PUBLIC);
        let images = BaseImages { runtime, ..self.toolchain.images };
        Ok(Self { toolchain: Toolchain { images, ..self.toolchain }, folder: None, program: Program::Runtime { environment: Vec::new(), files: vec![served], .. }, ..self })
    }

    // --- [DOCKERFILES]

    pub(crate) fn release(&self) -> String {
        let (packaging, base, files): (&[Instruction], _, &[FileCopy]) = match &self.program {
            Program::Workspace { .. } => (&[], BUILD.to_owned(), &[]),
            Program::Runtime { packaging, files, .. } => (packaging, self.toolchain.images.runtime.reference.whole(), files),
        };
        let steps = [self.installation.instructions.as_slice(), &self.build.instructions, packaging].concat();
        let build = Stage { name: BUILD, base: WORKSPACE.to_owned(), instructions: iter::once(context(SOURCES)).chain(steps).collect(), .. };
        dockerfile([self.workspace(), build, Stage { name: "runtime", base, instructions: self.start().chain(copies(files)).collect(), .. }])
    }

    pub(crate) fn environment(&self) -> String {
        let instructions = self.start().collect();
        match &self.program {
            Program::Workspace { .. } => dockerfile([self.workspace(), Stage { name: "development", base: WORKSPACE.to_owned(), instructions, .. }]),
            Program::Runtime { .. } => dockerfile([Stage { name: "runtime", base: self.toolchain.images.runtime.reference.whole(), instructions, .. }]),
        }
    }

    pub(crate) fn installation(&self) -> Option<(String, Files<'static>)> {
        let Step { instructions, .. } = &self.installation;
        (!instructions.is_empty()).then(|| {
            let sources = Stage { name: "sources", base: WORKSPACE.to_owned(), instructions: vec![context(SOURCES)], .. };
            let installation = Stage { name: "installation", base: "sources".to_owned(), instructions: instructions.clone(), .. };
            (dockerfile([self.workspace(), sources, installation]), Files::Difference { from: "sources", to: "installation" })
        })
    }

    pub(crate) fn revision(&self) -> Option<(String, Files<'static>)> {
        let installed = (!self.installation.instructions.is_empty()).then_some(Instruction::Archive(INSTALLATION));
        let instructions = installed.into_iter().chain([context(SOURCES)]).chain(self.build.instructions.iter().cloned()).collect();
        let build = Stage { name: BUILD, base: WORKSPACE.to_owned(), instructions, .. };
        match &self.program {
            Program::Workspace { .. } if self.build.instructions.is_empty() => None,
            Program::Workspace { .. } => Some((dockerfile([self.workspace(), build]), Files::Difference { from: WORKSPACE, to: BUILD })),
            Program::Runtime { files, .. } => {
                let files = Stage { name: "files", base: "scratch".to_owned(), instructions: copies(files).collect(), .. };
                Some((dockerfile([self.workspace(), build, files]), Files::Stage))
            }
        }
    }

    // --- [STAGES]

    fn workspace(&self) -> Stage {
        let Self { toolchain: Toolchain { images, builder_packages, root, .. }, setup, dependencies: Step { inputs, instructions }, .. } = self;
        let arguments = [("TARGETPLATFORM", None), ("TARGETARCH", None), ("SOURCE_DATE_EPOCH", Some("315532800"))];
        let arguments = arguments.map(|(name, default)| Instruction::Argument { name: name.to_owned(), default: default.map(str::to_owned) });
        let files = (*inputs != Inputs { .. }).then(|| context(DEPENDENCIES));
        let before = arguments.into_iter().chain(builder_packages.clone()).chain([Instruction::Folder(root.clone())]);
        let instructions = before.chain(setup.iter().cloned()).chain(files).chain(instructions.iter().cloned()).collect();
        Stage { name: WORKSPACE, base: images.builder.reference.whole(), native: self.native, instructions }
    }

    fn start(&self) -> impl Iterator<Item = Instruction> {
        let (Program::Workspace { environment } | Program::Runtime { environment, .. }) = &self.program;
        self.toolchain.runtime_packages.iter().chain(environment).cloned().chain(self.folder.clone().map(Instruction::Folder))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn dockerfile(stages: impl IntoIterator<Item = Stage>) -> String { stages.into_iter().format("\n").to_string() }

pub(crate) fn file_server(folder: Option<&str>) -> String {
    let served = folder.map(|folder| Instruction::Copy(FileCopy { from: BUILD_CONTEXT.to_owned(), files: Selection::Whole(format!("/{folder}")), to: PUBLIC.to_owned() }));
    dockerfile([Stage { name: "runtime", base: IMAGES.static_web_server.reference.whole(), instructions: served.into_iter().collect(), .. }])
}

fn context(folder: &str) -> Instruction { Instruction::Copy(FileCopy { from: BUILD_CONTEXT.to_owned(), files: Selection::Whole(format!("/{folder}")), to: in_repository("") }) }

pub(super) fn dependencies_at(paths: BTreeSet<String>) -> Instruction {
    Instruction::Copy(FileCopy { from: BUILD_CONTEXT.to_owned(), files: Selection::Parts { root: format!("/{DEPENDENCIES}"), paths }, to: in_repository("") })
}

pub(super) fn from_build(files: Selection, to: &str) -> FileCopy { FileCopy { from: BUILD.to_owned(), files, to: to.to_owned() } }

fn copies(files: &[FileCopy]) -> impl Iterator<Item = Instruction> { files.iter().cloned().map(Instruction::Copy) }
