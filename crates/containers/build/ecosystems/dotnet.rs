use core::cmp::Reverse;
use core::iter;
use core::str::FromStr;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use derive_more::FromStrError;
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
const HOSTS: [&str; 5] = [GLOBAL, "NuGet.Config", "NuGet.config", "nuget.config", "Directory.Build.rsp"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
pub enum Level {
    Major,
    Minor,
    Feature,
    Patch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum RollForward {
    #[display("disable")]
    Disable,
    #[display("{_0}")]
    Nearest(Level),
    #[display("latest{_0:?}")]
    Latest(Level),
}

impl FromStr for RollForward {
    type Err = FromStrError;

    fn from_str(stated: &str) -> Result<Self, FromStrError> {
        let stated = stated.to_ascii_lowercase();
        match stated.strip_prefix("latest") {
            Some(level) => level.parse().map(Self::Latest),
            None if stated == "disable" => Ok(Self::Disable),
            None => stated.parse().map(Self::Nearest),
        }
    }
}

#[derive(Default, Deserialize)]
struct Global {
    sdk: Option<Sdk>,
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

fn select(path: &str, Sdk { version, roll_forward, allow_prerelease }: Sdk) -> Result<[&'static PinnedImage; 2], EcosystemError> {
    let (wanted, roll) = match version {
        Some(version) => (version, roll_forward.unwrap_or(RollForward::Nearest(Level::Patch))),
        None => (Version::new(0, 0, 0), RollForward::Latest(Level::Major)),
    };
    let band = |version: &Version| [version.major, version.minor, version.patch / 100];
    let admits = |held: &Version| match roll {
        RollForward::Disable => *held == wanted,
        RollForward::Nearest(level) | RollForward::Latest(level) =>
            held.cmp_precedence(&wanted).is_ge() && iter::zip(band(held), band(&wanted)).take(level as usize).all(|(held, wanted)| held == wanted),
    };
    let previews = allow_prerelease.unwrap_or(true) || !wanted.pre.is_empty();
    let satisfying = releases::<Version>(&IMAGES.dotnet_sdk).filter(|(held, _)| (previews || held.pre.is_empty()) && admits(held));
    let found = satisfying.max_by_key(|(held, _)| match roll {
        RollForward::Disable | RollForward::Latest(_) => (false, Reverse([0; 3]), held.clone()),
        RollForward::Nearest(level) => (level == Level::Patch && *held == wanted, Reverse(band(held)), held.clone()),
    });
    let images = found.and_then(|(held, sdk)| Some([sdk, releases::<Version>(&IMAGES.dotnet_runtime).find(|(runtime, _)| runtime.major == held.major)?.1]));
    images.ok_or_else(|| EcosystemError::Unrolled { path: PathBuf::from(path), version: wanted, roll })
}

pub(super) async fn read<E: From<EcosystemError>>(application: &Application, workspace: &Workspace<'_>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E> {
    const SCRIPT: &str = concat!(
        r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
sdk=$(dirname "$(readlink -f "$(command -v dotnet)")")/sdk/$(dotnet --version)
export MSBUILD_EXE_PATH="$sdk/MSBuild.dll" MsBuildSkipEagerWildCardEvaluationRegexes=.
script=$(mktemp -d)/inputs.fsx
cat > "$script" <<'SCRIPT'
"#,
        include_str!("dotnet.fsx"),
        r#"SCRIPT
dotnet fsi --exec --quiet "-r:$sdk/Microsoft.Build.dll" "-r:$sdk/Microsoft.Build.Framework.dll" "$script" "$1""#
    );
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
    let images = application.images(|| select(&global, sdk.unwrap_or_default()))?;
    let printed = workspace.ask(run, &images.builder.reference, is_input, SCRIPT, [in_repository(project)]).await?;
    let Evaluated { projects, imports, stated, aot } = decode(&format!("MSBuild's evaluation of `{project}`"), &printed)?;
    let manifests = projects.iter().map(|path| from_repository(path)).collect::<Result<BTreeSet<_>, _>>()?;
    let folders = manifests.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let hosted = folders.iter().flat_map(|source| workspace.above(source, &HOSTS));
    let locks = manifests.iter().flat_map(|member| {
        let name = Path::new(member).file_stem().and_then(OsStr::to_str).unwrap_or_default();
        ["packages.lock.json", &format!("packages.{name}.lock.json")].map(|lock| join(folder(member), lock))
    });
    let imported = imports.iter().filter_map(|path| from_repository(path).ok());
    let files = hosted.chain(locks.chain(imported).filter(|path| held.contains_key(path))).collect::<BTreeSet<_>>();
    let linked = linked(workspace, &folders, &stated);
    let sources = folders.into_iter().chain(linked.into_iter().filter(|path| !files.contains(path))).collect();
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, images, steps: steps(application, workspace, aot)?, .. })
}

fn linked(workspace: &Workspace<'_>, folders: &BTreeSet<String>, stated: &[PathBuf]) -> Vec<String> {
    let outside = |path: &String| !folders.iter().any(|folder| Path::new(path).starts_with(folder));
    let (patterns, paths): (Vec<_>, Vec<_>) = stated.iter().filter_map(|path| from_repository(path).ok()).filter(outside).partition(|path| path.contains(['*', '?']));
    let patterns = patterns.into_iter().map(|pattern| pattern.replace('[', r"\[")).collect::<Vec<_>>();
    let matched =
        workspace.held.keys().filter(|path| outside(path) && patterns.iter().any(|pattern| wildmatch(pattern.as_str().into(), path.as_str().into(), wildmatch::Mode::NO_MATCH_SLASH_LITERAL)));
    let named = paths.into_iter().filter(|path| workspace.held.contains_key(path));
    named.chain(matched.cloned()).collect()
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
