use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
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
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, decode, from_repository, in_repository, join, normalize, release, text};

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

fn is_host(path: &Path) -> bool { matches!(path.file_name().and_then(OsStr::to_str), Some("global.json" | "NuGet.Config" | "NuGet.config" | "nuget.config" | "Directory.Build.rsp")) }

fn is_import(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("props" | "targets" | "projitems")) }

pub(super) fn is_input(path: &Path) -> bool {
    let [file, extension] = [path.file_name(), path.extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    is_host(path) || is_import(path) || extension.ends_with("proj") || file.starts_with("packages.") && file.ends_with(".lock.json")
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

pub(super) async fn read<E: From<EcosystemError>>(
    application: &Application,
    project: &Path,
    manifests: &BTreeMap<String, Vec<u8>>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1 DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER=1 MSBUILDDISABLENODEREUSE=1
dotnet msbuild "$1" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath="$tmp/graph.json" -m -nr:false -nologo -verbosity:quiet "-bl:$tmp/restore.binlog;ProjectImports=ZipFile" >&2
cat "$tmp/graph.json"
printf '\0'
cat "$tmp/restore.ProjectImports.zip""#;
    let project = normalize(project);
    let global = Path::new(&project).ancestors().skip(1).find_map(|above| manifests.get_key_value(&join(above.to_str()?, "global.json")));
    let root = global.map_or("", |(path, _)| folder(path));
    let unlisted = |path: &str| EcosystemError::Unlisted { folder: PathBuf::from(path), root: PathBuf::from(root) };
    manifests.contains_key(&project).ok_or_else(|| unlisted(&project))?;
    let (stated, Global { sdk }) = match global {
        Some((path, bytes)) => {
            let commented = str::from_utf8(text(bytes)).map_err(EcosystemError::malformed(path))?;
            (path.as_str(), jsonc_parser::parse_to_serde_value(commented, &ParseOptions::default()).map_err(EcosystemError::malformed(path))?)
        }
        None => ("global.json", Global::default()),
    };
    let images = application.images(|| select(stated, sdk))?;
    let evaluated = manifests.iter().filter(|(path, _)| is_input(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice()));
    let printed = run(Evaluation::script(&images.builder, evaluated, in_repository(root), SCRIPT, [in_repository(&project)])).await?;
    let (graph, imports) = printed.split_once_str("\0").unwrap_or((&printed, &[]));
    let Graph { restore } = decode(&format!("the restore graph of `{project}`"), graph)?;
    let projects = restore.into_iter().map(|(key, IgnoredAny)| from_repository(Path::new(&*key))).collect::<Result<BTreeSet<_>, _>>()?;
    projects.contains(&project).ok_or_else(|| unlisted(&project))?;
    let sources = projects.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let ancestors = sources.iter().flat_map(|path| Path::new(path).ancestors()).collect::<BTreeSet<_>>();
    let hosted = manifests.keys().filter(|path| is_host(Path::new(path)) && ancestors.contains(Path::new(folder(path)))).cloned();
    let locks = projects.iter().flat_map(|member| {
        let name = Path::new(member).file_stem().and_then(OsStr::to_str).unwrap_or_default();
        ["packages.lock.json", &format!("packages.{name}.lock.json")].map(|lock| join(folder(member), lock))
    });
    let archive = ZipArchive::from_slice(imports).map_err(EcosystemError::malformed(format!("MSBuild's imports of `{project}`")))?;
    let imported = archive.entries().filter_map(|entry| {
        let path = from_repository(&Path::new("/").join(entry.ok()?.file_path().try_normalize().ok()?.as_ref())).ok()?;
        is_import(Path::new(&path)).then_some(path)
    });
    let files = hosted.chain(locks.chain(imported).filter(|path| manifests.contains_key(path))).collect();
    Ok(BuildInputs { root: root.to_owned(), files, manifests: projects, sources, images, steps: steps(application, root, &project)?, .. })
}

fn steps(application: &Application, root: &str, project: &str) -> Result<Steps, EcosystemError> {
    const OUT: &str = "/out";
    let output = if application.command.is_some() { in_repository(folder(project)) } else { OUT.to_owned() };
    let member = shlex::try_quote(project.strip_prefix(root).unwrap_or(project).trim_start_matches('/'))?;
    let runtime = packaged(&output);
    Ok(Steps {
        native: true,
        prelude: Some("ENV NUGET_SCRATCH=/root/.nuget/scratch".to_owned()),
        install: Some(format!("dotnet restore {member} -a $TARGETARCH{}", if application.command.is_some() { "" } else { " -p:SelfContained=true" })),
        stores: &["/root/.nuget"],
        build: application.custom().or_else(|| Some(format!("dotnet publish {member} -a $TARGETARCH --self-contained -o {OUT}"))),
        output,
        runtime,
        ..
    })
}
