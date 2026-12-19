use core::cmp::Reverse;
use core::iter;
use core::ops::ControlFlow;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jsonc_parser::ParseOptions;
use oci_spec::distribution::Reference;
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

fn is_host(path: &str) -> bool { matches!(path.rsplit_once('/').map_or(path, |(_, file)| file), "global.json" | "NuGet.Config" | "NuGet.config" | "nuget.config" | "Directory.Build.rsp") }

pub(super) fn msbuild(path: &str) -> bool {
    match path.rsplit_once('.') {
        Some((before, "props" | "targets" | "projitems")) => !before.is_empty() && !before.ends_with('/'),
        Some((before, ext)) if ext.ends_with("proj") => !ext.contains('/') && !before.is_empty() && !before.ends_with('/'),
        Some((_, "json" | "Config" | "config" | "rsp")) => is_host(path),
        Some(_) | None => false,
    }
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
    const RESTORE: &str = "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json -nologo -verbosity:quiet >&2 && cat /tmp/graph.json";
    const PREPROCESS: &str = "for project; do dotnet msbuild \"$project\" -preprocess -nologo || exit; done";
    #[expect(clippy::expect_used, reason = "Each pinned SDK image is a reference whose tag opens with its release's `major.minor.patch`")]
    static RELEASES: LazyLock<[(u64, u64, u64); SDKS.len()]> = LazyLock::new(|| {
        SDKS.map(|images| {
            let image = images.build.parse::<Reference>().expect("a pinned SDK image reference");
            let Version { major, minor, patch, pre: _, build: _ } = Version::parse(image.tag().expect("a pinned image's tag")).expect("a pinned image's release");
            (major, minor, patch)
        })
    });
    fn folder(path: &str) -> &str { path.trim_end_matches('/').rsplit_once('/').map_or("", |(above, _)| above) }
    fn held<'text>(repo: &str, text: &'text str) -> Option<&'text str> { text.starts_with(repo).then(|| Path::new(text).strip_prefix(repo).ok().and_then(Path::to_str)).flatten() }
    fn evaluation<'snap>(image: &'static str, files: BTreeMap<&'snap str, &'snap [u8]>, root: &str, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'snap> {
        Evaluation { image, files, workdir: in_repo(root), command: iter::chain(["sh", "-c", script, "sh"].map(str::to_owned), arguments).collect() }
    }
    let project = match project.to_str().map(|text| text.strip_prefix("./").unwrap_or(text)) {
        Some(text) if !text.starts_with('/') && !text.ends_with('/') && !text.contains("//") && !text.split('/').any(|part| part == ".") => Cow::Borrowed(text),
        _ => Cow::Owned(spell_path(project)),
    };
    let base = folder(&project);
    let located = iter::successors((!base.is_empty()).then_some(base), |above| above.rsplit_once('/').map(|(parent, _)| parent))
        .try_fold(String::new(), |mut candidate, above| {
            candidate.clear();
            candidate.reserve(above.len() + "/global.json".len());
            candidate.push_str(above);
            candidate.push_str("/global.json");
            snapshot.get_key_value(candidate.as_str()).map_or(ControlFlow::Continue(candidate), ControlFlow::Break)
        })
        .break_value()
        .or_else(|| snapshot.get_key_value("global.json"));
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
    }?;
    let evaluated = snapshot.iter().filter(|(path, _)| msbuild(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let repo = in_repo("");
    let projects = {
        let printed = run(evaluation(images.build, evaluated.clone(), root, RESTORE, [in_repo(&project)])).await?;
        let Graph { restore } = zirbana_document::read(&printed).map_err(|source| ImageError::Json { input: Input::Graph(PathBuf::from(project.as_ref())), source })?;
        restore
            .into_iter()
            .map(|(key, IgnoredAny)| held(&repo, &key).map(str::to_owned).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(key.into_owned()), root: PathBuf::from(root) }))
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    let covers =
        |dir: &str| (dir.is_empty() && !projects.is_empty()) || projects.iter().map(|member| folder(member)).any(|at| at == dir || at.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/')));
    let hosted = evaluated.keys().copied().filter(|&path| is_host(path) && covers(folder(path))).map(str::to_owned).collect::<BTreeSet<_>>();
    let files = {
        let preprocessed = run(evaluation(images.build, evaluated, root, PREPROCESS, projects.iter().map(|member| in_repo(member)))).await?;
        let preprocessed = str::from_utf8(&preprocessed).map_err(|source| ImageError::Text { input: Input::Preprocessed(PathBuf::from(root)), source })?;
        preprocessed.match_indices(repo.as_str()).fold(hosted, |mut files, (at, _)| {
            let added: Option<&str> = try {
                let (before, rest) = preprocessed.split_at_checked(at)?;
                before.chars().rev().take_while(|&ch| ch != '\n').all(char::is_whitespace).then_some(())?;
                let path = held(&repo, rest.split_once('\n').map_or(rest, |(line, _)| line).trim_end())?;
                (msbuild(path) && !files.contains(path) && !projects.contains(path) && snapshot.contains_key(path)).then_some(path)?
            };
            added.into_iter().for_each(|path| _ = files.insert(path.to_owned()));
            files
        })
    };
    let sources = projects.iter().map(|member| folder(member).to_owned()).collect();
    Ok(Closure { root: root.to_owned(), files, manifests: projects, sources, stubs: BTreeSet::new(), installed: true, images })
}
