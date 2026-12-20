use core::cmp::Reverse;
use core::iter;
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

use crate::closure::{Closure, Evaluation, Images, Input, join, spell_path};
use crate::error::ImageError;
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

fn is_host(path: &str) -> bool {
    matches!(Path::new(path).file_name().and_then(std::ffi::OsStr::to_str), Some("global.json" | "NuGet.Config" | "NuGet.config" | "nuget.config" | "Directory.Build.rsp"))
}

fn imports(preprocessed: &str) -> impl Iterator<Item = &str> {
    preprocessed.split("<!--").skip(1).filter_map(|opened| {
        let (record, _) = opened.split_once("-->")?;
        let mut fields = record.lines().map(str::trim).filter(|line| !line.is_empty());
        let divider = fields.next().filter(|line| line.len() > 1 && line.bytes().all(|byte| byte == b'='))?;
        fields.next()?.strip_prefix("<Import")?.chars().next().filter(|next| next.is_ascii_whitespace() || *next == '>')?;
        (fields.next_back()? == divider).then_some(())?;
        fields.next_back()
    })
}

pub(super) fn msbuild(path: &str) -> bool {
    match Path::new(path).extension().and_then(std::ffi::OsStr::to_str) {
        Some("props" | "targets" | "projitems") => true,
        Some(extension) if extension.ends_with("proj") => true,
        Some("json")
            if Path::new(path).file_name().and_then(std::ffi::OsStr::to_str).is_some_and(|file| file == "packages.lock.json" || (file.starts_with("packages.") && file.ends_with(".lock.json"))) =>
            true,
        Some("json" | "Config" | "config" | "rsp") => is_host(path),
        Some(_) | None => false,
    }
}

pub(crate) async fn read<E>(project: &Path, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ImageError> {
    const SDKS: [Images; 2] = [
        Images { build: crate::closure::IMAGES.dotnet_sdk_11, run: crate::closure::IMAGES.dotnet_runtime_11, manager: None },
        Images { build: crate::closure::IMAGES.dotnet_sdk_10, run: crate::closure::IMAGES.dotnet_runtime_10, manager: None },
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
    static RELEASES: LazyLock<[Version; SDKS.len()]> = LazyLock::new(|| {
        SDKS.map(|images| {
            let image = images.build.parse::<Reference>().expect("a pinned SDK image reference");
            Version::parse(image.tag().expect("a pinned image's tag")).expect("a pinned image's release")
        })
    });
    fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }
    fn held<'text>(repo: &str, text: &'text str) -> Option<&'text str> { Path::new(text).strip_prefix(repo).ok().and_then(Path::to_str) }
    fn evaluation<'snap>(image: &'static str, files: BTreeMap<&'snap str, &'snap [u8]>, root: &str, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'snap> {
        Evaluation { image, files, workdir: in_repo(root), command: iter::chain(["sh", "-c", script, "sh"].map(str::to_owned), arguments).collect() }
    }
    let project = spell_path(project);
    let located = Path::new(&project).ancestors().skip(1).find_map(|above| snapshot.get_key_value(&join(above.to_str()?, "global.json")));
    let (root, global) = match located {
        Some((path, bytes)) => {
            let text = str::from_utf8(bytes).map_err(|source| ImageError::Text { input: Input::File(PathBuf::from(path)), source })?;
            let decoded = jsonc_parser::parse_to_serde_value::<Global>(text.strip_prefix('\u{feff}').unwrap_or(text), &STRICT);
            let Global { sdk } = decoded.map_err(|source| ImageError::Global { path: PathBuf::from(path), source })?;
            (folder(path), sdk.map(|sdk| (path.as_str(), sdk)))
        }
        None => ("", None),
    };
    snapshot.contains_key(&project).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(root) })?;
    let band = |(major, minor, patch): (u64, u64, u64)| (major, minor, patch / 100);
    let [newest, ..] = SDKS;
    let images = match global {
        None => Ok(newest),
        Some((path, Sdk { version: Some(wanted), roll_forward, allow_prerelease })) => {
            let roll = roll_forward.unwrap_or(RollForward::Patch);
            let target = (wanted.major, wanted.minor, wanted.patch);
            let exact = wanted.pre.is_empty() && wanted.build.is_empty();
            iter::zip(SDKS, RELEASES.iter())
                .filter(|(_, release)| allow_prerelease.unwrap_or(true) || release.pre.is_empty())
                .map(|(images, release)| (images, (release.major, release.minor, release.patch)))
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
        Some((path, Sdk { version: None, roll_forward, allow_prerelease })) => match roll_forward.unwrap_or(RollForward::LatestMajor) {
            RollForward::LatestMajor => iter::zip(SDKS, RELEASES.iter())
                .find(|(_, release)| allow_prerelease.unwrap_or(true) || release.pre.is_empty())
                .map(|(images, _)| images)
                .ok_or_else(|| ImageError::Unversioned { path: PathBuf::from(path), roll: RollForward::LatestMajor }),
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
        let Graph { restore } = zirbana_document::wire::read(&printed).map_err(|source| ImageError::Json { input: Input::Graph(PathBuf::from(&project)), source })?;
        restore
            .into_iter()
            .map(|(key, IgnoredAny)| held(&repo, &key).map(str::to_owned).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(key.into_owned()), root: PathBuf::from(root) }))
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    projects.contains(&project).then_some(()).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(root) })?;
    let covers = |dir: &str| projects.iter().any(|member| Path::new(member).starts_with(dir));
    let locks = projects
        .iter()
        .flat_map(|member| {
            let name = Path::new(member).file_stem().and_then(std::ffi::OsStr::to_str);
            iter::chain([join(folder(member), "packages.lock.json")], name.map(|name| join(folder(member), &format!("packages.{name}.lock.json"))))
        })
        .filter(|path| snapshot.contains_key(path));
    let hosted = evaluated.keys().copied().filter(|&path| is_host(path) && covers(folder(path))).collect::<Vec<_>>();
    let files = {
        let preprocessed = run(evaluation(images.build, evaluated, root, PREPROCESS, projects.iter().map(|member| in_repo(member)))).await?;
        let preprocessed = str::from_utf8(&preprocessed).map_err(|source| ImageError::Text { input: Input::Preprocessed(PathBuf::from(root)), source })?;
        let imported = imports(preprocessed).filter_map(|line| held(&repo, line)).filter(|&path| !projects.contains(path) && snapshot.contains_key(path));
        iter::chain(hosted, imported).map(str::to_owned).chain(locks).collect()
    };
    let sources = projects.iter().map(|member| folder(member).to_owned()).collect();
    Ok(Closure { root: root.to_owned(), files, manifests: projects, sources, stubs: BTreeSet::new(), installed: true, images })
}
