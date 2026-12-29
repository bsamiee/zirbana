use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use jsonc_parser::ParseOptions;
use semver::Version;
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::PinnedImage;

use crate::development::Reaction;
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, Inputs, Project, decode, from_repository, in_repository, releases, text};
use crate::image::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::image::recipe::{Program, Purpose, Recipe, Toolchain, dependencies};

// --- [VALUES] --------------------------------------------------------------------------

const BUILD_CONFIGURATION_FILES: [&str; 6] = ["global.json", "Directory.Build.rsp", "packages.lock.json", "VERSION", ".version", "version.txt"];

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

#[derive(Deserialize)]
struct ProjectEvaluation {
    projects: Vec<PathBuf>,
    imports: Vec<PathBuf>,
    references: Vec<PathBuf>,
    extensions: Vec<PathBuf>,
    intermediates: Vec<PathBuf>,
    aot: bool,
    runtime: Runtime,
}

#[derive(Deserialize)]
struct Runtime {
    folder: String,
    framework: Option<u64>,
    supported: bool,
}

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

pub(super) fn is_project(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("csproj" | "fsproj" | "vbproj")) }

pub(super) fn runnable(path: &str, bytes: &[u8], manifests: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Option<String>)>, EcosystemError> {
    let read = |file: &str, source: &[u8]| quick_xml::de::from_reader::<_, ProjectFile>(text(source)).map_err(EcosystemError::malformed(file));
    let imported = |name: &str| Path::new(folder(path)).ancestors().find_map(|at| manifests.get_key_value(at.join(name).to_str()?)).map(|(file, source)| read(file, source)).transpose();
    let project = read(path, bytes)?;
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
    Ok(inferred.then(|| (name.to_owned(), program.map(|program| format!("./{program}")))))
}

pub(super) fn is_input(path: &Path) -> bool {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    BUILD_CONFIGURATION_FILES.contains(&file)
        || ["config", "xml"].iter().any(|kind| extension.eq_ignore_ascii_case(kind))
        || matches!(extension, "props" | "targets" | "projitems" | "nupkg")
        || extension.ends_with("proj")
}

pub(super) fn is_dependency_input(path: &Path) -> bool {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    let is_setting = ["global.json", "nuget.config", "packages.config", "packages.lock.json"].iter().any(|setting| file.eq_ignore_ascii_case(setting));
    is_setting || extension.ends_with("proj") || matches!(extension, "props" | "targets" | "sln" | "slnx" | "nupkg")
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }

// --- [EVALUATION]

fn select(root: &str, SdkSelection { version, roll_forward }: &SdkSelection, sdks: &'static [PinnedImage], framework: Option<u64>) -> Result<[&'static PinnedImage; 2], EcosystemError> {
    let requirement = version.clone().map(|version| (version, roll_forward.unwrap_or(RollForward::Patch)));
    let (minimum, roll) = requirement.unwrap_or((Version::new(0, 0, 0), RollForward::LatestMajor));
    let shared = match roll {
        RollForward::Disable => 4,
        RollForward::Patch | RollForward::LatestPatch => 3,
        RollForward::Feature | RollForward::LatestFeature => 2,
        RollForward::Minor | RollForward::LatestMinor => 1,
        RollForward::Major | RollForward::LatestMajor => 0,
    };
    let parts = |release: &Version| [release.major, release.minor, release.patch / 100, release.patch];
    let admitted = releases::<Version>(sdks).filter(|(sdk, _)| *sdk >= minimum && parts(sdk).iter().take(shared).eq(parts(&minimum).iter().take(shared)));
    let (sdk, image) = match roll {
        RollForward::Feature | RollForward::Minor | RollForward::Major => admitted.min_by_key(|(sdk, _)| (Some(sdk.major) != framework, sdk.clone())),
        RollForward::Disable | RollForward::Patch | RollForward::LatestPatch | RollForward::LatestFeature | RollForward::LatestMinor | RollForward::LatestMajor =>
            admitted.max_by_key(|(sdk, _)| (Some(sdk.major) == framework, sdk.clone())),
    }
    .unzip();
    let runtime = releases::<Version>(&IMAGES.dotnet_runtime).find(|(runtime, _)| sdk.as_ref().is_some_and(|sdk| runtime.major == sdk.major));
    let images = Option::zip(image, runtime).map(|(image, (_, runtime))| [image, runtime]);
    images.ok_or_else(|| EcosystemError::Unrolled { path: Path::new(root).join("global.json"), version: minimum, roll, offered: releases(sdks).map(|(sdk, _)| sdk).collect() })
}

pub(super) async fn read<E: From<EcosystemError>>(
    application: &Application,
    purpose: Purpose,
    project: &Path,
    files: &BTreeMap<String, Vec<u8>>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 POWERSHELL_TELEMETRY_OPTOUT=1
export DOTNET_HOST_PATH=$(command -v dotnet)
sdk=$(dirname "$(readlink -f "$DOTNET_HOST_PATH")")/sdk/$(dotnet --version)
export MSBUILD_EXE_PATH="$sdk/MSBuild.dll" MSBuildSDKsPath="$sdk/Sdks"
script=$1
shift
pwsh -NoProfile -CommandWithArgs "$script" "$sdk" "$@""#;
    let (project, global) = Project::locate(project, &[&[("global.json", ())]], files)?;
    let Project { root, path: entry, .. } = &project;
    files.contains_key(entry).ok_or_else(|| project.unlisted())?;
    let global = global.map(|file| file.read(|text| jsonc_parser::parse_to_serde_value::<GlobalJson>(text, &ParseOptions::default()))).transpose()?;
    let GlobalJson { sdk } = global.unwrap_or_default();
    let images = |sdks: &'static [PinnedImage], framework| application.images(|| select(root, &sdk, sdks, framework));
    let command = application.custom().filter(|_| purpose != Purpose::Development(Reaction::Reload));
    let properties: &[&str] = match (&command, purpose) {
        (Some(_), _) => &[],
        (None, Purpose::Release) => &RELEASE,
        (None, Purpose::Development(_)) => &DEVELOPMENT,
    };
    let response = project.above(folder(entry), &["Directory.Build.rsp"]).next().map_or_default(in_repository);
    let arguments = [include_str!("project-graph.ps1").to_owned(), in_repository(""), in_repository(entry), response].into_iter().chain(properties.iter().copied().map(str::to_owned));
    let builder = images(&IMAGES.dotnet_sdk, None)?.builder;
    let mut evaluation = project.evaluation(&builder, |path| is_input(Path::new(path)), SCRIPT, arguments);
    evaluation.files.extend(files.keys().filter(|path| !is_input(Path::new(path))).map(|path| (path.as_str(), [].as_slice())));
    let printed = run(Evaluation { network: true, secrets: &application.secrets, packages: &application.packages.builder, ..evaluation }).await?;
    let ProjectEvaluation { projects, imports, references, extensions, intermediates, aot, runtime } = decode(&format!("MSBuild's evaluation of `{entry}`"), &printed)?;
    let manifests = projects.iter().map(|path| from_repository(path)).collect::<Result<BTreeSet<_>, _>>()?;
    let folders = manifests.iter().map(|path| folder(path)).collect::<BTreeSet<_>>();
    let configuration = folders.iter().flat_map(|source| project.above(source, &BUILD_CONFIGURATION_FILES)).map(str::to_owned);
    let imported = imports.iter().filter_map(|path| from_repository(path).ok()).filter(|path| files.contains_key(path));
    let settings = configuration.chain(imported).collect::<BTreeSet<_>>();
    let linked = references
        .iter()
        .filter_map(|path| from_repository(path).ok())
        .filter(|path| files.contains_key(path) && !settings.contains(path) && !folders.iter().any(|source| Path::new(path).starts_with(source)));
    let extensions = extensions.iter().filter_map(|path| from_repository(path).ok()).collect::<BTreeSet<_>>();
    let local = files.keys().map(String::as_str).filter(|path| {
        let path = Path::new(path);
        path.extension() == Some(OsStr::new("nupkg")) || path.ends_with("Properties/launchSettings.json") || extensions.iter().any(|at| path.starts_with(at))
    });
    let sources = folders.iter().copied().map(str::to_owned).chain(linked).collect();
    let omitted = BuildInputs::omitted(local, &sources);
    let images = images(if aot { &IMAGES.dotnet_sdk_aot } else { &IMAGES.dotnet_sdk }, runtime.framework)?;
    let options = properties.iter().format_with("", |property, render| render(&format_args!(" -p:{property}"))).to_string();
    let (toolchain, recipe) = match (command, purpose) {
        (None, Purpose::Development(reaction)) => {
            let host = (runtime.supported || images.builder != builder).then_some(runtime.folder);
            develop(application, reaction, &project, images, host, &intermediates, &options)?
        }
        (command, Purpose::Release | Purpose::Development(_)) => release(application, &project, images, command, aot, &options)?,
    };
    Ok(BuildInputs { root: root.clone(), toolchain, dependencies: Inputs { paths: settings.into_iter().chain(manifests).collect(), .. }, sources, omitted, recipe, .. })
}

// --- [BUILD]

fn release(application: &Application, project: &Project<'_>, images: BaseImages, command: Option<Command>, aot: bool, options: &str) -> Result<(Toolchain, Recipe), EcosystemError> {
    const PACKAGES: &str = "/root/.nuget";
    let toolchain = Toolchain::new(application, images, None, &[PACKAGES])?;
    let member = project.quoted()?;
    let folder = in_repository(folder(&project.path));
    let publish = || (Command::Shell(format!("dotnet publish {member} -a $TARGETARCH -c Release --self-contained -o /out")), "/out".to_owned());
    let (build, output) = command.map_or_else(publish, |command| (command, folder.clone()));
    let recipe = Recipe {
        program: Program::Output,
        native: !aot,
        workspace: restore(&toolchain, project, PACKAGES, Vec::new(), format!("dotnet restore {member} -a $TARGETARCH{options}")),
        build: toolchain.build(application, &project.root, build, &[])?,
        output: output.clone(),
        copies: vec![FileCopy { from: "build".to_owned(), files: Selection::Whole(output), to: folder }],
        ..
    };
    Ok((toolchain, recipe))
}

fn develop(
    application: &Application,
    reaction: Reaction,
    project: &Project<'_>,
    images: BaseImages,
    host: Option<String>,
    intermediates: &[PathBuf],
    options: &str,
) -> Result<(Toolchain, Recipe), EcosystemError> {
    const DOWNLOADS: &str = "/root/.local/share/NuGet";
    const OUTPUT: &str = "/out";
    let toolchain = Toolchain::new(application, images, None, &[DOWNLOADS])?;
    let member = project.quoted()?;
    let folder = in_repository(folder(&project.path));
    let (contained, property, runtime) = match host {
        Some(host) => {
            let frameworks = Selection::Parts { root: host.clone(), paths: ["host", "shared"].map(str::to_owned).into() };
            let installed = FileCopy { from: toolchain.images.builder.reference.whole(), files: frameworks, to: host.clone() };
            (None, "", vec![Instruction::Copy(installed), Instruction::Environment(vec![("DOTNET_ROOT", host)])])
        }
        None => (Some(("SelfContained", "true".to_owned())), " -p:SelfContained=true", Vec::new()),
    };
    let variables = iter::once(("IsImplicitlyTriggeredBuild", "true".to_owned())).chain(contained).collect();
    let workspace = restore(&toolchain, project, DOWNLOADS, variables, format!("dotnet restore {member}{property}"));
    let recipe = match reaction {
        Reaction::Restart => {
            let publish = Command::Shell(format!("dotnet publish {member} --no-restore -o {OUTPUT}{options}{property}"));
            let outputs = intermediates.iter().filter_map(|path| Some(in_repository(&from_repository(path).ok()?))).collect::<Vec<_>>();
            Recipe {
                program: Program::Output,
                workspace,
                build: toolchain.compile(application, &project.root, publish, &outputs.iter().map(String::as_str).collect::<Vec<_>>(), "")?,
                output: OUTPUT.to_owned(),
                runtime,
                copies: vec![FileCopy { from: "build".to_owned(), files: Selection::Whole(OUTPUT.to_owned()), to: folder }],
                ..
            }
        }
        Reaction::Reload => {
            let watcher = [
                ("ASPNETCORE_ENVIRONMENT", "Development"),
                ("DOTNET_USE_POLLING_FILE_WATCHER", "false"),
                ("DOTNET_WATCH_RESTART_ON_RUDE_EDIT", "true"),
                ("DOTNET_WATCH_SUPPRESS_BROWSER_REFRESH", "true"),
            ];
            let watcher = Instruction::Environment(watcher.map(|(name, value)| (name, value.to_owned())).into());
            Recipe { program: Program::Workspace, workspace, build: Vec::new(), output: folder, runtime: vec![watcher], copies: Vec::new(), .. }
        }
    };
    Ok((toolchain, recipe))
}

fn restore(toolchain: &Toolchain, project: &Project<'_>, store: &str, variables: Vec<(&'static str, String)>, command: String) -> Vec<Instruction> {
    let environment = iter::once(("NUGET_SCRATCH", format!("{store}/scratch"))).chain(variables).collect();
    vec![Instruction::Environment(environment), Instruction::Folder(in_repository(&project.root)), dependencies(), toolchain.run(command)]
}
