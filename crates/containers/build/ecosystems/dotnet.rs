use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use jsonc_parser::ParseOptions;
use nonempty_collections::NEVec;
use semver::Version;
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::PinnedImage;

use crate::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::ecosystems::recipe::{Inputs, Program, Purpose, Reaction, Recipe, Step, Toolchain, from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, Evaluation, IMAGES, Project, Reading, Role, Runnable, decode, folder, in_repository, releases, text};

// --- [VALUES] --------------------------------------------------------------------------

const CONFIGURATION: [&str; 5] = ["global.json", "Directory.Build.rsp", "VERSION", ".version", "version.txt"];

const RELEASE: [&str; 2] = ["SelfContained=true", "Configuration=Release"];
const DEVELOPMENT: [&str; 8] = [
    "SelfContained=false",
    "Configuration=Debug",
    "PublishAot=false",
    "PublishTrimmed=false",
    "PublishSingleFile=false",
    "PublishReadyToRun=false",
    "RunAOTCompilation=false",
    "CompressionEnabled=false",
];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SDK]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "camelCase")]
pub enum RollForward {
    Disable,
    Patch,
    Feature,
    Minor,
    Major,
    LatestPatch,
    LatestFeature,
    LatestMinor,
    LatestMajor,
}

#[derive(Default, Deserialize)]
struct GlobalJson {
    #[serde(default)]
    sdk: SdkSelection,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SdkSelection {
    #[serde_as(as = "Option<DisplayFromStr>")]
    version: Option<Version>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    roll_forward: Option<RollForward>,
}

impl SdkSelection {
    fn images(&self, root: &str, sdks: &'static [PinnedImage], framework: Option<u64>) -> Result<[&'static PinnedImage; 2], EcosystemError> {
        let stated = self.version.clone().map(|version| (version, self.roll_forward.unwrap_or(RollForward::Patch)));
        let (minimum, roll) = stated.unwrap_or((Version::new(0, 0, 0), RollForward::LatestMajor));
        let shared = match roll {
            RollForward::Disable => 4,
            RollForward::Patch | RollForward::LatestPatch => 3,
            RollForward::Feature | RollForward::LatestFeature => 2,
            RollForward::Minor | RollForward::LatestMinor => 1,
            RollForward::Major | RollForward::LatestMajor => 0,
        };
        let parts = |release: &Version| [release.major, release.minor, release.patch / 100, release.patch];
        let admitted = releases::<Version>(sdks).filter(|(sdk, _)| *sdk >= minimum && iter::zip(parts(sdk), parts(&minimum)).take(shared).all(|(part, required)| part == required));
        let selected = match roll {
            RollForward::Feature | RollForward::Minor | RollForward::Major => admitted.min_by_key(|(sdk, _)| (Some(sdk.major) != framework, sdk.clone())),
            RollForward::Disable | RollForward::Patch | RollForward::LatestPatch | RollForward::LatestFeature | RollForward::LatestMinor | RollForward::LatestMajor =>
                admitted.max_by_key(|(sdk, _)| (Some(sdk.major) == framework, sdk.clone())),
        };
        let images = selected.and_then(|(sdk, image)| Some([image, releases::<Version>(&IMAGES.dotnet_runtime).find(|(runtime, _)| runtime.major == sdk.major)?.1]));
        images.ok_or_else(|| EcosystemError::Unrolled { path: Path::new(root).join("global.json"), version: minimum, roll, offered: releases(sdks).map(|(sdk, _)| sdk).collect() })
    }
}

// --- [PROJECT_FILES]

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ProjectFile {
    #[serde(rename = "@Sdk")]
    sdk: Option<String>,
    #[serde(default, rename = "Sdk")]
    additional_sdks: Vec<Sdk>,
    #[serde(default, rename = "PropertyGroup")]
    properties: Vec<Properties>,
}

#[derive(Deserialize)]
struct Sdk {
    #[serde(rename = "@Name")]
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Properties {
    #[serde(rename = "@Condition")]
    condition: Option<String>,
    output_type: Vec<Property>,
    assembly_name: Vec<Property>,
    is_test_project: Vec<Property>,
}

#[derive(Deserialize)]
struct Property {
    #[serde(rename = "@Condition")]
    condition: Option<String>,
    #[serde(default, rename = "$text")]
    value: String,
}

// --- [PROJECT_GRAPH]

#[derive(Deserialize)]
struct ProjectGraph {
    projects: BTreeSet<String>,
    imports: BTreeSet<String>,
    references: BTreeSet<String>,
    extensions: BTreeSet<String>,
    intermediates: BTreeSet<String>,
    aot: bool,
    runtime: Runtime,
}

#[derive(Deserialize)]
struct Runtime {
    folder: String,
    framework: Option<u64>,
    supported: bool,
}

struct EntryProject<'files> {
    application: &'files Application,
    purpose: Purpose,
    project: Project<'files>,
    sdk: SdkSelection,
    evaluator: &'files PinnedImage,
}

impl EntryProject<'_> {
    fn global_properties(&self) -> &'static [&'static str] {
        match (self.application.custom(self.purpose), self.purpose) {
            (Some(_), _) => &[],
            (None, Purpose::Release) => &RELEASE,
            (None, Purpose::Development(_)) => &DEVELOPMENT,
        }
    }

    fn inputs(&self, graph: &ProjectGraph) -> [Inputs; 2] {
        let ProjectGraph { projects, imports, references, extensions, .. } = graph;
        let files = self.project.files;
        let folders = projects.iter().map(|path| folder(path)).collect::<BTreeSet<_>>();
        let configuration = folders.iter().flat_map(|source| self.project.above(source, &CONFIGURATION)).map(str::to_owned);
        let settings = configuration.chain(imports.iter().filter(|path| files.contains_key(*path)).cloned()).collect::<BTreeSet<_>>();
        let is_outside = |path: &&String| !folders.iter().any(|source| Path::new(path).starts_with(source));
        let linked = references.iter().filter(|path| files.contains_key(*path) && !settings.contains(*path)).filter(is_outside).cloned();
        let sources = folders.iter().map(|source| (*source).to_owned()).chain(linked).collect();
        let omitted = files.keys().map(String::as_str).filter(|path| {
            let path = Path::new(path);
            path.extension() == Some(OsStr::new("nupkg")) || path.ends_with("Properties/launchSettings.json") || extensions.iter().any(|at| path.starts_with(at))
        });
        [Inputs { paths: settings.into_iter().chain(projects.iter().cloned()).collect(), .. }, Inputs { paths: sources, .. }.without(omitted)]
    }

    fn recipe(&self, printed: &[u8]) -> Result<Recipe, EcosystemError> {
        const DOWNLOADS: &str = "/root/.local/share/NuGet";
        const OUTPUT: &str = "/out";
        let Self { application, purpose, project, sdk, evaluator } = self;
        let graph = decode::<ProjectGraph>(&format!("MSBuild's evaluation of `{}`", project.path), printed)?;
        let [dependencies, sources] = self.inputs(&graph);
        let ProjectGraph { intermediates, aot, runtime, .. } = graph;
        let images @ [builder, _] = application.images(|| sdk.images(&project.root, if aot { &IMAGES.dotnet_sdk_aot } else { &IMAGES.dotnet_sdk }, runtime.framework))?;
        let toolchain = Toolchain::new(application, project, images, None, &[DOWNLOADS])?;

        let (member, folder) = (project.quoted()?, in_repository(folder(&project.path)));
        let host = (runtime.supported || builder != *evaluator).then_some(runtime.folder);
        let options = self.global_properties().iter().flat_map(|&property| [" -p:", property]).collect::<String>();
        let self_contained = if host.is_some() { "" } else { " -p:SelfContained=true" };
        let command = application.custom(*purpose);
        let (native, properties, restore) = match (&command, purpose) {
            (None, Purpose::Development(_)) => (false, vec![Some("IsImplicitlyTriggeredBuild"), host.is_none().then_some("SelfContained")], self_contained.to_owned()),
            (_, Purpose::Release) | (Some(_), Purpose::Development(_)) => (command.is_none() && !aot, Vec::new(), format!(" -a $TARGETARCH{options}")),
        };
        let publish = |options: &str| Command::Shell(format!("dotnet publish {member} --no-restore -o {OUTPUT}{options}"));
        let program = |built: &str, environment| Program::Runtime { environment, files: vec![from_build(Selection::Whole(built.to_owned()), &folder)], .. };
        let (instructions, output, program) = match (command, purpose) {
            (Some(command), _) => (toolchain.build(command), folder.as_str(), program(&folder, Vec::new())),
            (None, Purpose::Release) => (toolchain.build(publish(&restore)), OUTPUT, program(OUTPUT, Vec::new())),
            (None, Purpose::Development(Reaction::Restart)) => {
                let compiled = intermediates.iter().map(|at| (in_repository(at), None));
                let shared = host.map(|host| {
                    let files = Selection::Parts { root: host.clone(), paths: ["host", "shared"].map(str::to_owned).into() };
                    let installed = FileCopy { from: toolchain.images.builder.reference.whole(), files, to: host.clone() };
                    [Instruction::Copy(installed), Instruction::Environment(vec![("DOTNET_ROOT", host)])]
                });
                (toolchain.compile(publish(&format!("{options}{self_contained}")), compiled, ""), OUTPUT, program(OUTPUT, shared.into_iter().flatten().collect()))
            }
            (None, Purpose::Development(Reaction::Reload)) => {
                let watcher = [
                    ("ASPNETCORE_ENVIRONMENT", "Development"),
                    ("DOTNET_USE_POLLING_FILE_WATCHER", "false"),
                    ("DOTNET_WATCH_RESTART_ON_RUDE_EDIT", "true"),
                    ("DOTNET_WATCH_SUPPRESS_BROWSER_REFRESH", "true"),
                ];
                (Vec::new(), folder.as_str(), Program::Workspace { environment: vec![Instruction::Environment(watcher.map(|(name, value)| (name, value.to_owned())).into())] })
            }
        };
        let properties = properties.into_iter().flatten().map(|name| (name, "true".to_owned()));
        let output = output.to_owned();
        let variables = iter::once(("NUGET_SCRATCH", format!("{DOWNLOADS}/scratch"))).chain(properties).collect();
        Ok(Recipe {
            setup: vec![Instruction::Environment(variables)],
            dependencies: Step { inputs: dependencies, instructions: vec![toolchain.run(format!("dotnet restore {member} --locked-mode{restore}"))] },
            build: Step { inputs: sources, instructions },
            toolchain,
            native,
            folder: Some(folder),
            output,
            program,
            ..
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

pub(super) fn is_project(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("csproj" | "fsproj" | "vbproj")) }

pub(super) fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Runnable>, EcosystemError> {
    let read = |file: &str, source: &[u8]| quick_xml::de::from_reader::<_, ProjectFile>(text(source)).map_err(EcosystemError::malformed(file));
    let imported = |name: &str| Path::new(folder(path)).ancestors().find_map(|at| files.get_key_value(at.join(name).to_str()?)).map(|(file, source)| read(file, source)).transpose();
    let project = read(path, files.get(path).map_or_default(Vec::as_slice))?;
    let layers = [imported("Directory.Build.props")?, Some(project), imported("Directory.Build.targets")?];
    let active = layers.iter().flatten().flat_map(|file| &file.properties).filter(|group| group.condition.is_none());
    let property = |pick: fn(&Properties) -> &[Property]| active.clone().flat_map(pick).rfind(|item| item.condition.is_none()).map(|item| item.value.trim());
    let sdks = layers.iter().flatten().flat_map(|file| file.sdk.iter().flat_map(|names| names.split(';')).chain(file.additional_sdks.iter().map(|item| item.name.as_str())));
    let launch = property(|group| &group.output_type).map_or_else(
        || sdks.filter_map(|value| value.trim().split('/').next()).any(|name| matches!(name, "Microsoft.NET.Sdk.Web" | "Microsoft.NET.Sdk.Worker")),
        |kind| kind.eq_ignore_ascii_case("Exe") || kind.eq_ignore_ascii_case("WinExe"),
    );
    let tests = property(|group| &group.is_test_project).is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let name = Path::new(path).file_stem().and_then(OsStr::to_str).unwrap_or_default();
    let program = property(|group| &group.assembly_name).map(|assembly| assembly.replace("$(MSBuildProjectName)", name)).filter(|assembly| assembly != name);
    let inferred = launch && !tests && program.as_ref().is_none_or(|assembly| !assembly.is_empty() && !assembly.contains("$("));
    let runnable = || Runnable {
        application: Application { project: name.to_owned(), ecosystem: Ecosystem::Dotnet { project: PathBuf::from(path) }, .. },
        entry: program.map(|program| NEVec::new(format!("./{program}"))),
    };
    Ok(inferred.then(runnable))
}

pub(super) fn role(path: &Path) -> Option<Role> {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default().to_ascii_lowercase());
    match (file.as_str(), extension.as_str()) {
        ("global.json" | "nuget.config" | "packages.config", _) | (_, "nupkg" | "props" | "sln" | "slnx" | "targets") => Some(Role::Dependency),
        (file, "json") if file.starts_with("packages.") && file.ends_with(".lock.json") => Some(Role::Dependency),
        (_, extension) if extension.ends_with("proj") => Some(Role::Dependency),
        ("directory.build.rsp" | "version" | ".version" | "version.txt", _) | (_, "config" | "projitems" | "xml") => Some(Role::Configuration),
        _ => None,
    }
}

// --- [EVALUATION]

fn is_expanded(files: &BTreeMap<String, Vec<u8>>) -> impl Fn(&Path) -> bool {
    let texts = files.iter().filter(|(path, _)| role(Path::new(path)).is_some()).filter_map(|(_, bytes)| str::from_utf8(bytes).ok());
    let words = texts.flat_map(|text| text.split(|mark: char| mark.is_whitespace() || "\"'<>;,".contains(mark))).filter(|word| !word.is_empty()).collect::<HashSet<_>>();
    let is_outward = words.iter().any(|word| word.contains('*') && (word.contains("..") || word.contains("$(") || word.starts_with('/')));
    let names = words.iter().filter_map(|word| word.rsplit(['/', '\\']).next()).collect::<HashSet<_>>();
    move |path| is_outward || path.file_name().and_then(OsStr::to_str).is_some_and(|name| names.contains(name))
}

pub(super) fn read<'files>(application: &'files Application, purpose: Purpose, project: &Path, files: &'files BTreeMap<String, Vec<u8>>) -> Result<Reading<'files>, EcosystemError> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 POWERSHELL_TELEMETRY_OPTOUT=1
export DOTNET_HOST_PATH=$(command -v dotnet)
sdk=$(dirname "$(readlink -f "$DOTNET_HOST_PATH")")/sdk/$(dotnet --version)
export MSBUILD_EXE_PATH="$sdk/MSBuild.dll" MSBuildSDKsPath="$sdk/Sdks"
script=$1
shift
pwsh -NoProfile -CommandWithArgs "$script" "$sdk" "$@""#;
    let (project, global) = Project::locate(project, &[&[("global.json", ())]], files)?;
    files.contains_key(&project.path).ok_or_else(|| project.unlisted())?;
    let global = global.map(|file| file.read(|text| jsonc_parser::parse_to_serde_value::<GlobalJson>(text, &ParseOptions::default()))).transpose()?;
    let GlobalJson { sdk } = global.unwrap_or_default();
    let [evaluator, _] = application.images(|| sdk.images(&project.root, &IMAGES.dotnet_sdk, None))?;
    let entry = EntryProject { application, purpose, project, sdk, evaluator };
    let response = entry.project.above(folder(&entry.project.path), &["Directory.Build.rsp"]).next().map_or_default(in_repository);
    let arguments = [include_str!("project-graph.ps1").to_owned(), in_repository(""), in_repository(&entry.project.path), response];
    let arguments = arguments.into_iter().chain(entry.global_properties().iter().map(|&property| property.to_owned()));
    let is_expanded = is_expanded(files);
    let evaluation = entry.project.evaluation(evaluator, |path| role(Path::new(path)).is_some() || is_expanded(Path::new(path)), SCRIPT, arguments);
    let evaluation = Evaluation { network: true, secrets: &application.secrets, packages: &application.packages.builder, ..evaluation };
    Ok(Reading::Evaluation(evaluation, Box::new(move |printed: &[u8]| entry.recipe(printed))))
}
