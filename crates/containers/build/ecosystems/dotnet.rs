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
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, join, releases};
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_input(path: &Path) -> bool {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    BUILD_CONFIGURATION_FILES.contains(&file) || matches!(extension, "props" | "targets" | "projitems") || extension.ends_with("proj")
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
sdk=$(dirname "$(readlink -f "$(command -v dotnet)")")/sdk/$(dotnet --version)
pwsh -NoProfile -CommandWithArgs "$1" "$sdk" "$2" "$3""#;
    let (workspace, global) = Workspace::new(project, &[("global.json", ())], held)?;
    let Workspace { root, folder: entry, .. } = &workspace;
    held.contains_key(entry).ok_or_else(|| workspace.unlisted())?;
    let global = global.map(|file| file.read(|text| jsonc_parser::parse_to_serde_value::<GlobalJson>(text, &ParseOptions::default()))).transpose()?;
    let GlobalJson { sdk } = global.unwrap_or_default();
    let images = |sdks: &'static [PinnedImage]| application.images(|| select(root, &sdk, sdks));
    let response = workspace.above(folder(entry), &["Directory.Build.rsp"]).next();
    let arguments = iter::once(include_str!("project-graph.ps1").to_owned()).chain(iter::once(entry.as_str()).chain(response).map(in_repository));
    let printed = run(Evaluation { network: true, ..workspace.evaluation(&images(&IMAGES.dotnet_sdk)?.builder, |path| is_input(Path::new(path)), SCRIPT, arguments) }).await?;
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
