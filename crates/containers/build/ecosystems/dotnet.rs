use core::iter;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use gix::glob::wildmatch;
use jsonc_parser::ParseOptions;
use semver::Version;
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::PinnedImage;

use crate::definition::{Steps, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, join, releases, text};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const GLOBAL: &str = "global.json";
const RESPONSE: &str = "Directory.Build.rsp";
const HOSTS: [&str; 9] = [GLOBAL, RESPONSE, "NuGet.Config", "NuGet.config", "nuget.config", "packages.lock.json", "VERSION", ".version", "version.txt"];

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
struct Global {
    #[serde(default)]
    sdk: Sdk,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sdk {
    #[serde_as(as = "Option<DisplayFromStr>")]
    version: Option<Version>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    roll_forward: Option<RollForward>,
}

#[derive(Deserialize)]
struct Evaluated {
    projects: Vec<PathBuf>,
    imports: Vec<PathBuf>,
    stated: Vec<PathBuf>,
    aot: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_input(path: &Path) -> bool {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    HOSTS.contains(&file) || matches!(extension, "props" | "targets" | "projitems") || extension.ends_with("proj")
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }

fn select(path: &str, Sdk { version, roll_forward }: &Sdk, sdks: &'static [PinnedImage]) -> Result<[&'static PinnedImage; 2], EcosystemError> {
    let stated = version.clone().map(|version| (version, roll_forward.unwrap_or(RollForward::Patch)));
    let (wanted, roll) = stated.unwrap_or((Version::new(0, 0, 0), RollForward::LatestMajor));
    let (shared, newest) = match roll {
        RollForward::Disable => (4, true),
        RollForward::Patch | RollForward::LatestPatch => (3, true),
        RollForward::Feature => (2, false),
        RollForward::LatestFeature => (2, true),
        RollForward::Minor => (1, false),
        RollForward::LatestMinor => (1, true),
        RollForward::Major => (0, false),
        RollForward::LatestMajor => (0, true),
    };
    let parts = |release: &Version| [release.major, release.minor, release.patch / 100, release.patch];
    let mut admitted = releases::<Version>(sdks).filter(|(held, _)| *held >= wanted && iter::zip(parts(held), parts(&wanted)).take(shared).all(|(held, wanted)| held == wanted));
    let found = if newest { admitted.next_back() } else { admitted.next() };
    let images = found.and_then(|(held, sdk)| Some([sdk, releases::<Version>(&IMAGES.dotnet_runtime).find(|(runtime, _)| runtime.major == held.major)?.1]));
    images.ok_or_else(|| EcosystemError::Unrolled { path: PathBuf::from(path), version: wanted, roll, offered: releases(sdks).map(|(version, _)| version).collect() })
}

pub(super) async fn read<E: From<EcosystemError>>(application: &Application, workspace: &Workspace<'_>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 POWERSHELL_TELEMETRY_OPTOUT=1 MsBuildSkipEagerWildCardEvaluationRegexes=.
sdk=$(dirname "$(readlink -f "$(command -v dotnet)")")/sdk/$(dotnet --version)
script=$(mktemp -d)/inputs.ps1
printf %s "$1" > "$script"
shift
pwsh -NoProfile -File "$script" "$sdk" "$@""#;
    let Workspace { root, folder: project, held, .. } = workspace;
    held.contains_key(project).ok_or_else(|| workspace.unlisted())?;
    let global = join(root, GLOBAL);
    let Global { sdk } = match held.get(&global) {
        Some(bytes) => {
            let stated = str::from_utf8(text(bytes)).map_err(EcosystemError::malformed(&*global))?;
            jsonc_parser::parse_to_serde_value(stated, &ParseOptions::default()).map_err(EcosystemError::malformed(&*global))?
        }
        None => Global::default(),
    };
    let images = |sdks: &'static [PinnedImage]| application.images(|| select(&global, &sdk, sdks));
    let response = workspace.above(folder(project), &[RESPONSE]).into_iter().next();
    let arguments = iter::once(include_str!("dotnet.ps1").to_owned()).chain(iter::once(project).chain(&response).map(|path| in_repository(path)));
    let printed = run(Evaluation { network: true, ..workspace.evaluation(&images(&IMAGES.dotnet_sdk)?.builder, is_input, SCRIPT, arguments) }).await?;
    let Evaluated { projects, imports, stated, aot } = decode(&format!("MSBuild's evaluation of `{project}`"), &printed)?;
    let manifests = projects.iter().map(|path| from_repository(path)).collect::<Result<BTreeSet<_>, _>>()?;
    let folders = manifests.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let hosted = folders.iter().flat_map(|source| workspace.above(source, &HOSTS));
    let imported = imports.iter().filter_map(|path| from_repository(path).ok()).filter(|path| held.contains_key(path));
    let packages = held.keys().filter(|path| Path::new(path).extension() == Some(OsStr::new("nupkg"))).cloned();
    let files = hosted.chain(imported).chain(packages).collect::<BTreeSet<_>>();
    let linked = linked(workspace, &folders, &stated).filter(|path| !files.contains(path)).collect::<Vec<_>>();
    let images = images(if aot { &IMAGES.dotnet_sdk_aot } else { &IMAGES.dotnet_sdk })?;
    Ok(BuildInputs { root: root.clone(), files, manifests, sources: folders.into_iter().chain(linked).collect(), images, steps: steps(application, workspace, aot)?, .. })
}

fn linked(workspace: &Workspace<'_>, folders: &BTreeSet<String>, stated: &[PathBuf]) -> impl Iterator<Item = String> {
    let is_outside = |path: &String| !folders.iter().any(|folder| Path::new(path).starts_with(folder));
    let stated = stated.iter().filter_map(|path| from_repository(path).ok()).filter(is_outside).collect::<BTreeSet<_>>();
    let patterns = stated.iter().filter(|path| path.contains(['*', '?'])).map(|path| path.replace('[', r"\[")).collect::<Vec<_>>();
    let is_matched = move |path: &str| patterns.iter().any(|pattern| wildmatch(pattern.as_str().into(), path.into(), wildmatch::Mode::NO_MATCH_SLASH_LITERAL));
    workspace.held.keys().filter(move |path| stated.contains(*path) || is_matched(path) && is_outside(path)).cloned()
}

fn steps(application: &Application, workspace: &Workspace<'_>, aot: bool) -> Result<Steps, EcosystemError> {
    const OUT: &str = "/out";
    let (custom, member) = (application.command.is_some(), workspace.quoted()?);
    let output = if custom { in_repository(folder(&workspace.folder)) } else { OUT.to_owned() };
    let runtime = packaged(&output);
    Ok(Steps {
        native: !aot,
        prelude: Some("ENV NUGET_SCRATCH=/root/.nuget/scratch".to_owned()),
        install: Some(format!("dotnet restore {member} -a $TARGETARCH{}", if custom { "" } else { " -p:SelfContained=true -p:Configuration=Release" })),
        stores: &["/root/.nuget"],
        build: application.custom().or_else(|| Some(format!("dotnet publish {member} -a $TARGETARCH --self-contained -o {OUT}"))),
        output,
        runtime,
        ..
    })
}
