use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;
use jsonc_parser::ParseOptions;
use rawzip::ZipArchive;
use semver::Version;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{BorrowCow, DisplayFromStr, Map, serde_as};

use crate::definition::{Steps, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, join, release, text};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const GLOBAL: &str = "global.json";
const HOSTS: [&str; 5] = [GLOBAL, "NuGet.Config", "NuGet.config", "nuget.config", "Directory.Build.rsp"];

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
    allow_prerelease: Option<bool>,
}

#[serde_as]
#[derive(Deserialize)]
struct Graph<'graph> {
    #[serde(borrow)]
    #[serde_as(as = "Map<BorrowCow, _>")]
    restore: Vec<(Cow<'graph, str>, IgnoredAny)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_import(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("props" | "targets" | "projitems")) }

pub(super) fn is_input(path: &Path) -> bool {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    HOSTS.contains(&file) || is_import(path) || extension.ends_with("proj") || file.starts_with("packages.") && file.ends_with(".lock.json")
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }

fn select(path: &str, Sdk { version, roll_forward, allow_prerelease }: Sdk) -> Result<[&'static str; 2], EcosystemError> {
    const ASCENDING: [[&str; 2]; 2] = [[IMAGES.dotnet_sdk_10, IMAGES.dotnet_runtime_10], [IMAGES.dotnet_sdk_11, IMAGES.dotnet_runtime_11]];
    let roll = roll_forward.unwrap_or(if version.is_some() { RollForward::Patch } else { RollForward::LatestMajor });
    let wanted = version.unwrap_or(Version::new(0, 0, 0));
    let admits = |held: &Version| match roll {
        RollForward::Disable => *held == wanted,
        RollForward::Patch | RollForward::LatestPatch => (held.major, held.minor, held.patch / 100) == (wanted.major, wanted.minor, wanted.patch / 100),
        RollForward::Feature | RollForward::LatestFeature => (held.major, held.minor) == (wanted.major, wanted.minor),
        RollForward::Minor | RollForward::LatestMinor => held.major == wanted.major,
        RollForward::Major | RollForward::LatestMajor => true,
    };
    let mut satisfying = ASCENDING
        .into_iter()
        .filter(|[sdk, _]| release::<Version>(sdk).is_some_and(|held| (allow_prerelease.unwrap_or(true) || held.pre.is_empty()) && held.cmp_precedence(&wanted).is_ge() && admits(&held)));
    let found = match roll {
        RollForward::LatestPatch | RollForward::LatestFeature | RollForward::LatestMinor | RollForward::LatestMajor => satisfying.next_back(),
        RollForward::Disable | RollForward::Patch | RollForward::Feature | RollForward::Minor | RollForward::Major => satisfying.next(),
    };
    found.ok_or_else(|| EcosystemError::Unrolled { path: PathBuf::from(path), version: wanted.clone(), roll })
}

pub(super) async fn read<E: From<EcosystemError>>(application: &Application, workspace: &Workspace<'_>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1 DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER=1 MSBUILDDISABLENODEREUSE=1
tmp=$(mktemp -d)
dotnet msbuild "$1" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath="$tmp/graph.json" -m -nr:false -nologo -verbosity:quiet "-bl:$tmp/restore.binlog;ProjectImports=ZipFile" >&2
cat "$tmp/graph.json"
printf '\0'
cat "$tmp/restore.ProjectImports.zip""#;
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
    let images = application.images(|| select(&global, sdk))?;
    let printed = workspace.ask(run, &images.builder, is_input, SCRIPT, [in_repository(project)]).await?;
    let (graph, imports) = printed.split_once_str("\0").unwrap_or_default();
    let Graph { restore } = decode(&format!("the restore graph of `{project}`"), graph)?;
    let manifests = restore.into_iter().map(|(key, IgnoredAny)| from_repository(Path::new(&*key))).collect::<Result<BTreeSet<_>, _>>()?;
    manifests.contains(project).ok_or_else(|| workspace.unlisted())?;
    let sources = manifests.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let hosted = sources.iter().flat_map(|source| workspace.above(source, &HOSTS));
    let locks = manifests.iter().flat_map(|member| {
        let name = Path::new(member).file_stem().and_then(OsStr::to_str).unwrap_or_default();
        ["packages.lock.json", &format!("packages.{name}.lock.json")].map(|lock| join(folder(member), lock))
    });
    let archive = ZipArchive::from_slice(imports).map_err(EcosystemError::malformed(format!("MSBuild's imports of `{project}`")))?;
    let imported = archive.entries().filter_map(|entry| {
        let path = from_repository(&Path::new("/").join(entry.ok()?.file_path().try_normalize().ok()?.as_ref())).ok()?;
        is_import(Path::new(&path)).then_some(path)
    });
    let files = hosted.chain(locks.chain(imported).filter(|path| held.contains_key(path))).collect();
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, images, steps: steps(application, workspace)?, .. })
}

fn steps(application: &Application, workspace: &Workspace<'_>) -> Result<Steps, EcosystemError> {
    const OUT: &str = "/out";
    let (custom, member) = (application.command.is_some(), workspace.quoted()?);
    let output = if custom { in_repository(folder(&workspace.folder)) } else { OUT.to_owned() };
    let runtime = packaged(&output);
    Ok(Steps {
        native: true,
        prelude: Some("ENV NUGET_SCRATCH=/root/.nuget/scratch".to_owned()),
        install: Some(format!("dotnet restore {member} -a $TARGETARCH{}", if custom { "" } else { " -p:SelfContained=true" })),
        stores: &["/root/.nuget"],
        build: application.custom().or_else(|| Some(format!("dotnet publish {member} -a $TARGETARCH --self-contained -o {OUT}"))),
        output,
        runtime,
        ..
    })
}
