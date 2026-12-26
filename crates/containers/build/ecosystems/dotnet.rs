use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use gix::glob::wildmatch;
use jsonc_parser::ParseOptions;
use semver::Version;
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::PinnedImage;

use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, join, releases, text};
use crate::image::dockerfile::{Steps, packaged};

// --- [VALUES] --------------------------------------------------------------------------

const BUILD_CONFIGURATION_FILES: [&str; 9] = ["global.json", "Directory.Build.rsp", "NuGet.Config", "NuGet.config", "nuget.config", "packages.lock.json", "VERSION", ".version", "version.txt"];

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
    aot: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Project {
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

pub(super) fn is_project(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("csproj" | "fsproj" | "vbproj")) }

pub(super) fn runnable(path: &str, bytes: &[u8], held: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Option<String>)>, EcosystemError> {
    let read = |file: &str, source: &[u8]| quick_xml::de::from_reader::<_, Project>(text(source)).map_err(EcosystemError::malformed(file));
    let imported = |name: &str| Path::new(folder(path)).ancestors().find_map(|at| held.get_key_value(at.join(name).to_str()?)).map(|(file, source)| read(file, source)).transpose();
    let project = read(path, bytes)?;
    let files = [imported("Directory.Build.props")?, Some(project), imported("Directory.Build.targets")?];
    let active = files.iter().flatten().flat_map(|file| &file.properties).filter(|group| group.condition.is_none());
    let property = |pick: fn(&Properties) -> &[Property]| active.clone().flat_map(pick).rfind(|item| item.condition.is_none()).map(|item| item.value.trim());
    let sdks = files.iter().flatten().flat_map(|file| file.sdk.iter().flat_map(|names| names.split(';')).chain(file.additional_sdks.iter().map(|item| item.name.as_str())));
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
    BUILD_CONFIGURATION_FILES.contains(&file) || matches!(extension, "props" | "targets" | "projitems" | "nupkg") || extension.ends_with("proj")
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }

fn select(root: &str, SdkSelection { version, roll_forward }: &SdkSelection, sdks: &'static [PinnedImage]) -> Result<[&'static PinnedImage; 2], EcosystemError> {
    let requested = version.clone().map(|version| (version, roll_forward.unwrap_or(RollForward::Patch)));
    let (wanted, roll) = requested.unwrap_or((Version::new(0, 0, 0), RollForward::LatestMajor));
    let shared = match roll {
        RollForward::Disable => 4,
        RollForward::Patch | RollForward::LatestPatch => 3,
        RollForward::Feature | RollForward::LatestFeature => 2,
        RollForward::Minor | RollForward::LatestMinor => 1,
        RollForward::Major | RollForward::LatestMajor => 0,
    };
    let parts = |release: &Version| [release.major, release.minor, release.patch / 100, release.patch];
    let mut admitted = releases::<Version>(sdks).filter(|(held, _)| *held >= wanted && iter::zip(parts(held), parts(&wanted)).take(shared).all(|(held, wanted)| held == wanted));
    let found = if matches!(roll, RollForward::Feature | RollForward::Minor | RollForward::Major) { admitted.next() } else { admitted.next_back() };
    let images = found.and_then(|(held, sdk)| Some([sdk, releases::<Version>(&IMAGES.dotnet_runtime).find(|(runtime, _)| runtime.major == held.major)?.1]));
    images.ok_or_else(|| EcosystemError::Unrolled { path: PathBuf::from(join(root, "global.json")), version: wanted, roll, offered: releases(sdks).map(|(held, _)| held).collect() })
}

pub(super) async fn read<E: From<EcosystemError>>(
    application: &Application,
    project: &Path,
    held: &BTreeMap<String, Vec<u8>>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 POWERSHELL_TELEMETRY_OPTOUT=1 MsBuildSkipEagerWildCardEvaluationRegexes=.
export DOTNET_HOST_PATH=$(command -v dotnet)
sdk=$(dirname "$(readlink -f "$DOTNET_HOST_PATH")")/sdk/$(dotnet --version)
export MSBUILD_EXE_PATH="$sdk/MSBuild.dll" MSBuildSDKsPath="$sdk/Sdks"
pwsh -NoProfile -CommandWithArgs "$1" "$sdk" "$2" "$3""#;
    let (workspace, global) = Workspace::new(project, &[("global.json", ())], held)?;
    let Workspace { root, folder: entry, .. } = &workspace;
    held.contains_key(entry).ok_or_else(|| workspace.unlisted())?;
    let global = global.map(|file| file.read(|text| jsonc_parser::parse_to_serde_value::<GlobalJson>(text, &ParseOptions::default()))).transpose()?;
    let GlobalJson { sdk } = global.unwrap_or_default();
    let images = |sdks: &'static [PinnedImage]| application.images(|| select(root, &sdk, sdks));
    let response = workspace.above(folder(entry), &["Directory.Build.rsp"]).next();
    let arguments = iter::once(include_str!("project-graph.ps1").to_owned()).chain(iter::once(entry.as_str()).chain(response).map(in_repository));
    let printed = run(Evaluation {
        network: true,
        secrets: &application.secrets,
        packages: &application.packages.builder,
        ..workspace.evaluation(&images(&IMAGES.dotnet_sdk)?.builder, |path| is_input(Path::new(path)), SCRIPT, arguments)
    })
    .await?;
    let ProjectEvaluation { projects, imports, references, aot } = decode(&format!("MSBuild's evaluation of `{entry}`"), &printed)?;
    let manifests = projects.iter().map(|path| from_repository(path)).collect::<Result<BTreeSet<_>, _>>()?;
    let mut sources = manifests.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let configuration = sources.iter().flat_map(|source| workspace.above(source, &BUILD_CONFIGURATION_FILES)).map(str::to_owned);
    let imported = imports.iter().filter_map(|path| from_repository(path).ok()).filter(|path| held.contains_key(path));
    let packages = held.keys().filter(|path| Path::new(path).extension() == Some(OsStr::new("nupkg"))).cloned();
    let files = configuration.chain(imported).chain(packages).collect::<BTreeSet<_>>();
    let is_outside = |path: &String| !sources.iter().any(|source| Path::new(path).starts_with(source));
    let references = references.iter().filter_map(|path| from_repository(path).ok()).filter(is_outside).collect::<BTreeSet<_>>();
    let patterns = references.iter().filter(|path| path.contains(['*', '?'])).map(|path| path.replace('[', r"\[")).collect::<Vec<_>>();
    let is_matched = |path: &str| patterns.iter().any(|pattern| wildmatch(pattern.as_str().into(), path.into(), wildmatch::Mode::NO_MATCH_SLASH_LITERAL));
    let linked = held.keys().filter(|&path| !files.contains(path) && (references.contains(path) || is_matched(path) && is_outside(path))).cloned().collect::<Vec<_>>();
    sources.extend(linked);
    let images = images(if aot { &IMAGES.dotnet_sdk_aot } else { &IMAGES.dotnet_sdk })?;
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, images, steps: steps(application, &workspace, aot)?, .. })
}

fn steps(application: &Application, workspace: &Workspace<'_>, aot: bool) -> Result<Steps, EcosystemError> {
    let (output, member) = (application.command.is_none().then_some("/out"), workspace.quoted()?);
    Ok(Steps {
        native: !aot,
        prelude: Some("ENV NUGET_SCRATCH=/root/.nuget/scratch".to_owned()),
        install: Some(format!("dotnet restore {member} -a $TARGETARCH{}", if output.is_some() { " -p:SelfContained=true -p:Configuration=Release" } else { "" })),
        stores: &["/root/.nuget"],
        build: application.custom().unwrap_or_else(|| format!("dotnet publish {member} -a $TARGETARCH --self-contained -o /out")),
        output,
        runtime: output.map_or_else(|| packaged(&in_repository(folder(&workspace.folder))), packaged),
        ..
    })
}
