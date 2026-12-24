use core::cmp::Reverse;
use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jsonc_parser::ParseOptions;
use oci_spec::distribution::Reference;
use semver::Version;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{BorrowCow, DisplayFromStr, Map, serde_as};

use crate::definition::{Steps, Workspace, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{BuildInputs, EcosystemError, IMAGES, Images, Input, decode, in_repository, join, join_within, normalize};

// --- [VALUES] --------------------------------------------------------------------------

const SDKS: [Images; 2] = [
    Images { builder: IMAGES.dotnet_sdk_11, runtime: IMAGES.dotnet_runtime_11, package_manager: None },
    Images { builder: IMAGES.dotnet_sdk_10, runtime: IMAGES.dotnet_runtime_10, package_manager: None },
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

// --- [FILES]

fn is_host(path: &str) -> bool { matches!(Path::new(path).file_name().and_then(OsStr::to_str), Some("global.json" | "NuGet.Config" | "NuGet.config" | "nuget.config" | "Directory.Build.rsp")) }

fn is_import(path: &str) -> bool { matches!(Path::new(path).extension().and_then(OsStr::to_str), Some("props" | "targets" | "projitems")) }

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

pub(super) fn is_msbuild(path: &str) -> bool {
    let [file, extension] = [Path::new(path).file_name(), Path::new(path).extension()].map(|part| part.and_then(OsStr::to_str).unwrap_or_default());
    is_host(path) || is_import(path) || extension.ends_with("proj") || file.starts_with("packages.") && file.ends_with(".lock.json")
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }

// --- [SDK]

fn stated_sdk<'held>(project: &str, package_files: &'held BTreeMap<String, Vec<u8>>) -> Result<Option<(&'held str, Option<Sdk>)>, EcosystemError> {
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
    let located = Path::new(project).ancestors().skip(1).find_map(|above| package_files.get_key_value(&join(above.to_str()?, "global.json")));
    let read = |(path, bytes): (&'held String, &Vec<u8>)| {
        let input = || Input::File(PathBuf::from(path));
        let text = str::from_utf8(bytes).map_err(|source| EcosystemError::malformed(input(), source))?;
        let Global { sdk } = jsonc_parser::parse_to_serde_value(text.strip_prefix('\u{feff}').unwrap_or(text), &STRICT).map_err(|source| EcosystemError::malformed(input(), source))?;
        Ok((path.as_str(), sdk))
    };
    located.map(read).transpose()
}

fn select(path: &str, Sdk { version, roll_forward, allow_prerelease }: Sdk) -> Result<Images, EcosystemError> {
    #[expect(clippy::expect_used, reason = "Each pinned SDK image is a reference whose tag opens with its release's `major.minor.patch`")]
    static RELEASES: LazyLock<[Version; SDKS.len()]> = LazyLock::new(|| {
        SDKS.map(|images| {
            let image = images.builder.parse::<Reference>().expect("a pinned SDK image reference");
            Version::parse(image.tag().expect("a pinned image's tag")).expect("a pinned image's release")
        })
    });
    let roll = roll_forward.unwrap_or(if version.is_some() { RollForward::Patch } else { RollForward::LatestMajor });
    let unversioned = || EcosystemError::Unversioned { path: PathBuf::from(path), roll };
    let wanted = version.or_else(|| (roll == RollForward::LatestMajor).then(|| Version::new(0, 0, 0))).ok_or_else(unversioned)?;
    let band = |held: &Version| (held.major, held.minor, held.patch / 100);
    let admits = |release: &Version| match roll {
        RollForward::Disable => *release == wanted,
        RollForward::Patch | RollForward::LatestPatch => band(release) == band(&wanted),
        RollForward::Feature | RollForward::LatestFeature => (release.major, release.minor) == (wanted.major, wanted.minor),
        RollForward::Minor | RollForward::LatestMinor => release.major == wanted.major,
        RollForward::Major | RollForward::LatestMajor => true,
    };
    let nearest = |release: &Version| match roll {
        RollForward::Disable | RollForward::Patch => (*release == wanted, Reverse((0, 0, 0))),
        RollForward::Feature | RollForward::Minor | RollForward::Major => (*release == wanted, Reverse(band(release))),
        RollForward::LatestPatch | RollForward::LatestFeature | RollForward::LatestMinor | RollForward::LatestMajor => (false, Reverse((0, 0, 0))),
    };
    iter::zip(SDKS, RELEASES.iter())
        .filter(|&(_, release)| (allow_prerelease.unwrap_or(true) || release.pre.is_empty()) && release.cmp_precedence(&wanted).is_ge() && admits(release))
        .max_by_key(|&(_, release)| (nearest(release), release))
        .map(|(images, _)| images)
        .ok_or_else(|| EcosystemError::Unrolled { path: PathBuf::from(path), version: wanted.clone(), roll })
}

// --- [INPUTS]

pub(super) async fn build_inputs<E>(project: &Path, package_files: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E>
where E: From<EcosystemError> {
    const ENVIRONMENT: &str = "export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1 DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER=1 MSBUILDDISABLENODEREUSE=1";
    const RESTORE: &str = "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json -m -nr:false -nologo -verbosity:quiet >&2 && cat /tmp/graph.json";
    const PREPROCESS: &str = r#"tmp=$(mktemp -d) || exit
trap 'rm -rf "$tmp"' EXIT
jobs=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 1)
printf '%s\0' "$@" | xargs -0 -n 1 -P "$jobs" sh -c 'output=$(mktemp "$1/XXXXXXXX.xml") && dotnet msbuild "$2" -preprocess:"$output" -nologo -nr:false' sh "$tmp" >&2 &&
sed -n '/^[[:space:]]*<!--[[:space:]]*$/,/^[[:space:]]*-->[[:space:]]*$/p' "$tmp"/*.xml"#;
    fn held(repo: &str, text: &str) -> Option<String> {
        let within = Path::new(text).strip_prefix(repo).ok().and_then(Path::to_str)?;
        join_within("", within).ok().filter(|path| !path.is_empty())
    }
    fn evaluation<'snap>(image: &'static str, files: BTreeMap<&'snap str, &'snap [u8]>, root: &str, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'snap> {
        Evaluation { image, files, folder: in_repository(root), command: iter::chain(["sh".to_owned(), "-c".to_owned(), format!("{ENVIRONMENT}\n{script}"), "sh".to_owned()], arguments).collect() }
    }
    let project = normalize(project);
    let stated = stated_sdk(&project, package_files)?;
    let root = stated.as_ref().map_or("", |(path, _)| folder(path));
    package_files.contains_key(&project).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(root) })?;
    let [newest, ..] = SDKS;
    let images = match stated {
        Some((path, Some(sdk))) => select(path, sdk)?,
        Some((_, None)) | None => newest,
    };
    let evaluated = package_files.iter().filter(|(path, _)| is_msbuild(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let repo = in_repository("");
    let projects = {
        let printed = run(evaluation(images.builder, evaluated.clone(), root, RESTORE, [in_repository(&project)])).await?;
        let Graph { restore } = decode(&printed).map_err(|source| EcosystemError::malformed(Input::Graph(PathBuf::from(&project)), source))?;
        restore
            .into_iter()
            .map(|(key, IgnoredAny)| held(&repo, &key).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(key.into_owned()), root: PathBuf::from(root) }))
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    projects.contains(&project).then_some(()).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(root) })?;
    let sources = projects.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let ancestors = sources.iter().flat_map(|path| Path::new(path).ancestors()).collect::<BTreeSet<_>>();
    let hosted = evaluated.keys().copied().filter(|&path| is_host(path) && ancestors.contains(Path::new(folder(path)))).collect::<BTreeSet<_>>();
    let candidates = evaluated.keys().copied().filter(|&path| !projects.contains(path) && is_import(path)).collect::<BTreeSet<_>>();
    let locks = projects
        .iter()
        .flat_map(|member| {
            let name = Path::new(member).file_stem().and_then(OsStr::to_str);
            iter::chain([join(folder(member), "packages.lock.json")], name.map(|name| join(folder(member), &format!("packages.{name}.lock.json"))))
        })
        .filter(|path| package_files.contains_key(path))
        .collect::<BTreeSet<_>>();
    let imported = if candidates.is_empty() {
        BTreeSet::new()
    } else {
        let inputs = evaluated.into_iter().filter(|&(path, _)| projects.contains(path) || hosted.contains(path) || candidates.contains(path) || locks.contains(path)).collect();
        let printed = run(evaluation(images.builder, inputs, root, PREPROCESS, projects.iter().map(|member| in_repository(member)))).await?;
        let text = str::from_utf8(&printed).map_err(|source| EcosystemError::malformed(Input::Preprocessed(PathBuf::from(root)), source))?;
        imports(text).filter_map(|line| held(&repo, line)).filter(|path| candidates.contains(path.as_str())).collect()
    };
    let files = hosted.into_iter().map(str::to_owned).chain(imported).chain(locks).collect();
    Ok(BuildInputs { root: root.to_owned(), files, manifests: projects, sources, placeholders: BTreeSet::new(), installed: true, images })
}

pub(crate) fn steps(Workspace { folder, member, .. }: Workspace<'_>, custom: bool) -> Result<Steps, shlex::QuoteError> {
    const OUT: &str = "/out";
    let output = if custom { in_repository(folder) } else { OUT.to_owned() };
    let project = shlex::try_quote(member)?;
    Ok(Steps {
        native: true,
        prelude: Some("ENV NUGET_SCRATCH=/root/.nuget/scratch".to_owned()),
        install: Some(format!("dotnet restore {project} -a $TARGETARCH{}", if custom { "" } else { " -p:SelfContained=true" })),
        stores: &["/root/.nuget"],
        build: Some(format!("dotnet publish {project} -a $TARGETARCH --self-contained -o {OUT}")),
        output: output.clone(),
        runtime: packaged(&output),
        ..
    })
}
