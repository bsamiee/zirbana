use core::cmp::Reverse;
use core::iter;
use core::ops::ControlFlow;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use futures::future::OptionFuture;
use jsonc_parser::ParseOptions;
use semver::Version;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{BorrowCow, DisplayFromStr, Map, serde_as};

use crate::ImageError;
use crate::closure::{Closure, Evaluation, Images, Input, spell_path};
use crate::recipe::in_repo;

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

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Global {
    sdk: Option<Sdk>,
}

#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sdk {
    #[serde_as(as = "Option<DisplayFromStr>")]
    version: Option<Version>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    roll_forward: Option<RollForward>,
}

#[serde_as]
#[derive(Deserialize)]
struct Graph<'graph> {
    #[serde(borrow)]
    #[serde_as(as = "Map<BorrowCow, _>")]
    restore: Vec<(Cow<'graph, str>, IgnoredAny)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const GLOBAL: &str = "global.json";

fn file_name(path: &str) -> &str { path.rsplit_once('/').map_or(path, |(_, file)| file) }

fn is_host(file: &str) -> bool { matches!(file, GLOBAL | "NuGet.Config" | "NuGet.config" | "nuget.config" | "Directory.Build.rsp") }

pub(super) fn msbuild(path: &str) -> bool {
    let file = file_name(path);
    is_host(file) || file.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && (matches!(ext, "props" | "targets" | "projitems") || ext.ends_with("proj")))
}

pub(crate) async fn read<E>(project: &Path, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ImageError> {
    const SDKS: [Images; 2] = [
        Images {
            build: "mcr.microsoft.com/dotnet/sdk:11.0.100@sha256:2794448a07118a6eaf00f29ab5d2bf44928517ce5ff86505a63a69230374f599",
            run: "mcr.microsoft.com/dotnet/runtime-deps:11.0.0@sha256:b392cb6e185b0c02cd8066b8b3b2e78d58f7cc15ba5d52ea3e2bfe8f3c0060f9",
            manager: None,
        },
        Images {
            build: "mcr.microsoft.com/dotnet/sdk:10.0.404@sha256:8c6edfb26c85153f236d26efebd9ad349aec403583f343f201ee67838b23658d",
            run: "mcr.microsoft.com/dotnet/runtime-deps:10.0.15@sha256:e6702e45635272155c2aa35568bcbdb975595c0afa73e2656a973d0a87703282",
            manager: None,
        },
    ];
    const STRICT: ParseOptions = ParseOptions {
        allow_comments: true,
        allow_loose_object_property_names: false,
        allow_trailing_commas: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    };
    const ENV: [&str; 6] = ["env", "DOTNET_CLI_TELEMETRY_OPTOUT=1", "DOTNET_NOLOGO=1", "DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1", "DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER=1", "MSBUILDDISABLENODEREUSE=1"];
    const RESTORE: &str = concat!(
        "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json ",
        "-property:RestoreEnablePackagePruning=false -property:RestorePackagePruningDefault=false ",
        "-property:DisableCheckingDuplicateNuGetItems=true -property:RestoreDotnetCliToolReferences=false ",
        "-m -nr:false -nologo -verbosity:quiet >&2 && cat /tmp/graph.json",
    );
    const PREPROCESS: &str = concat!(
        "repo=$1; shift; tmp=$(mktemp -d) || exit; trap 'rm -rf \"$tmp\"' EXIT; ",
        "jobs=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 1); ",
        "printf '%s\\0' \"$@\" | xargs -0 -n 1 -P \"$jobs\" sh -c ",
        "'dotnet msbuild \"$3\" -preprocess:\"$2/$$.xml\" -nologo -nr:false >&2 || exit; ",
        "grep -F \"$1/\" \"$2/$$.xml\" >> \"$2/$$.out\"; rc=$?; rm -f \"$2/$$.xml\"; [ \"$rc\" -le 1 ]' ",
        "sh \"$repo\" \"$tmp\" && LC_ALL=C sort -u \"$tmp\"/*.out",
    );
    #[expect(clippy::expect_used, reason = "Each pinned SDK image is a tagged reference whose tag opens with its release's `major.minor.patch`")]
    static RELEASES: LazyLock<[(u64, u64, u64); SDKS.len()]> = LazyLock::new(|| {
        SDKS.map(|images| {
            let tag = file_name(images.build).split_once(':').map(|(_, rest)| rest.split_once('@').map_or(rest, |(tag, _)| tag)).expect("a pinned image's tag");
            let Version { major, minor, patch, pre: _, build: _ } = Version::parse(tag).expect("a pinned image's release");
            (major, minor, patch)
        })
    });
    fn folder(path: &str) -> &str { path.trim_end_matches('/').rsplit_once('/').map_or("", |(above, _)| above) }
    fn held<'text>(repo: &str, text: &'text str) -> Option<&'text str> {
        match text.strip_prefix(repo) {
            Some("") => Some(""),
            Some(rest) => rest.strip_prefix('/').map(|path| path.trim_start_matches('/')),
            None => None,
        }
    }
    fn evaluation<'snap>(image: &'static str, files: BTreeMap<&'snap str, &'snap [u8]>, workdir: String, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'snap> {
        Evaluation { image, files, workdir, command: iter::chain(ENV, ["sh", "-c", script, "sh"]).map(str::to_owned).chain(arguments).collect() }
    }
    let project = match project.to_str().map(|text| text.strip_prefix("./").unwrap_or(text)) {
        Some(text) if !text.starts_with('/') && !text.ends_with('/') && !text.contains("//") && !text.split('/').any(|part| part == ".") => Cow::Borrowed(text),
        _ => Cow::Owned(spell_path(project)),
    };
    let base = folder(&project);
    let located = iter::successors((!base.is_empty()).then_some(base), |above| above.rsplit_once('/').map(|(parent, _)| parent))
        .try_fold(String::new(), |mut candidate, above| {
            candidate.clear();
            candidate.reserve(above.len() + 1 + GLOBAL.len());
            candidate.push_str(above);
            candidate.push('/');
            candidate.push_str(GLOBAL);
            snapshot.get_key_value(candidate.as_str()).map_or(ControlFlow::Continue(candidate), ControlFlow::Break)
        })
        .break_value()
        .or_else(|| snapshot.get_key_value(GLOBAL));
    let (root, global) = match located {
        Some((path, bytes)) => {
            let text = str::from_utf8(bytes).map_err(|source| ImageError::Text { input: Input::File(PathBuf::from(path)), source })?;
            let decoded = jsonc_parser::parse_to_serde_value::<Global>(text.strip_prefix('\u{feff}').unwrap_or(text), &STRICT);
            let Global { sdk } = decoded.map_err(|source| ImageError::Global { path: PathBuf::from(path), source })?;
            (folder(path), sdk.map(|sdk| (path.as_str(), sdk)))
        }
        None => ("", None),
    };
    snapshot.contains_key(project.as_ref()).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(project.as_ref()), root: PathBuf::from(root) })?;
    let band = |(major, minor, patch): (u64, u64, u64)| (major, minor, patch / 100);
    let [newest, ..] = SDKS;
    let images = match global {
        None => Ok(newest),
        Some((path, Sdk { version: None, roll_forward })) => match roll_forward.unwrap_or(RollForward::LatestMajor) {
            RollForward::LatestMajor => Ok(newest),
            roll @ (RollForward::Disable
            | RollForward::Patch
            | RollForward::LatestPatch
            | RollForward::Feature
            | RollForward::LatestFeature
            | RollForward::Minor
            | RollForward::LatestMinor
            | RollForward::Major) => Err(ImageError::Unversioned { path: PathBuf::from(path), roll }),
        },
        Some((path, Sdk { version: Some(wanted), roll_forward })) => {
            let roll = roll_forward.unwrap_or(RollForward::Patch);
            let target = (wanted.major, wanted.minor, wanted.patch);
            let exact = wanted.pre.is_empty() && wanted.build.is_empty();
            iter::zip(SDKS, *RELEASES)
                .filter(|&(_, pin @ (major, minor, _))| {
                    pin >= target
                        && match roll {
                            RollForward::Disable => pin == target && exact,
                            RollForward::Patch | RollForward::LatestPatch => band(pin) == band(target),
                            RollForward::Feature | RollForward::LatestFeature => (major, minor) == (wanted.major, wanted.minor),
                            RollForward::Minor | RollForward::LatestMinor => major == wanted.major,
                            RollForward::Major | RollForward::LatestMajor => true,
                        }
                })
                .max_by_key(|&(_, pin)| match roll {
                    RollForward::Disable | RollForward::Patch => (pin == target && exact, Reverse((0, 0, 0)), pin),
                    RollForward::Feature | RollForward::Minor | RollForward::Major => (false, Reverse(band(pin)), pin),
                    RollForward::LatestPatch | RollForward::LatestFeature | RollForward::LatestMinor | RollForward::LatestMajor => (false, Reverse((0, 0, 0)), pin),
                })
                .map(|(images, _)| images)
                .ok_or_else(|| ImageError::Unrolled { path: PathBuf::from(path), version: wanted, roll })
        }
    }?;
    let evaluated = snapshot.iter().filter(|(path, _)| msbuild(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let (repo, workdir) = (in_repo(""), in_repo(root));
    let projects = {
        let printed = run(evaluation(images.build, evaluated.clone(), workdir.clone(), RESTORE, [in_repo(&project)])).await?;
        let Graph { restore } = zirbana_document::read(&printed).map_err(|source| ImageError::Json { input: Input::Graph(PathBuf::from(project.as_ref())), source })?;
        restore
            .into_iter()
            .map(|(key, IgnoredAny)| held(&repo, &key).map(str::to_owned).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(key.into_owned()), root: PathBuf::from(root) }))
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    let sources = projects.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let ancestors = sources.iter().flat_map(|at| iter::successors(Some(at.as_str()), |dir| (!dir.is_empty()).then(|| folder(dir)))).collect::<BTreeSet<_>>();
    let (hosted, candidates) = evaluated.keys().copied().filter(|&path| !projects.contains(path)).partition::<Vec<_>, _>(|&path| is_host(file_name(path)) && ancestors.contains(folder(path)));
    let files = match OptionFuture::from(
        (!projects.is_empty() && !candidates.is_empty())
            .then(|| run(evaluation(images.build, evaluated, workdir, PREPROCESS, iter::chain([repo.clone()], projects.iter().map(|member| in_repo(member)))))),
    )
    .await
    .transpose()?
    {
        Some(preprocessed) => {
            let text = str::from_utf8(&preprocessed).map_err(|source| ImageError::Text { input: Input::Preprocessed(PathBuf::from(root)), source })?;
            let imported = text
                .match_indices(repo.as_str())
                .filter_map(|(at, _)| {
                    let (before, rest) = text.split_at_checked(at)?;
                    before.rsplit_once('\n').map_or(before, |(_, prefix)| prefix).trim_start().is_empty().then_some(())?;
                    let path = held(&repo, rest.split_once('\n').map_or(rest, |(line, _)| line).trim_end())?;
                    candidates.binary_search(&path).is_ok().then_some(path)
                })
                .collect::<BTreeSet<_>>();
            itertools::merge(hosted, imported).map(str::to_owned).collect()
        }
        None => hosted.into_iter().map(str::to_owned).collect(),
    };
    Ok(Closure { root: root.to_owned(), files, manifests: projects, sources, stubs: BTreeSet::new(), installed: true, images })
}
