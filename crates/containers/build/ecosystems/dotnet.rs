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

use crate::definition::{Steps, Workspace, cached, packaged, quote};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{BuildInputs, EcosystemError, IMAGES, Images, Input, decode, in_repository, join, join_within, normalize};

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

pub(super) fn is_msbuild(path: &str) -> bool {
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

pub(super) async fn build_inputs<E>(project: &Path, package_files: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E>
where E: From<EcosystemError> {
    const SDKS: [Images; 2] = [
        Images { builder: IMAGES.dotnet_sdk_11, runtime: IMAGES.dotnet_runtime_11, package_manager: None },
        Images { builder: IMAGES.dotnet_sdk_10, runtime: IMAGES.dotnet_runtime_10, package_manager: None },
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
    const ENVIRONMENT: &str = "export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1 DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER=1 MSBUILDDISABLENODEREUSE=1";
    const RESTORE: &str = "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json -m -nr:false -nologo -verbosity:quiet >&2 && cat /tmp/graph.json";
    const PREPROCESS: &str = r#"tmp=$(mktemp -d) || exit
trap 'rm -rf "$tmp"' EXIT
jobs=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 1)
printf '%s\0' "$@" | xargs -0 -n 1 -P "$jobs" sh -c 'dotnet msbuild "$2" -preprocess -nologo -nr:false > "$1/$.xml"' sh "$tmp" &&
sed -n '/^[[:space:]]*<!--[[:space:]]*$/,/^[[:space:]]*-->[[:space:]]*$/p' "$tmp"/*.xml"#;
    #[expect(clippy::expect_used, reason = "Each pinned SDK image is a reference whose tag opens with its release's `major.minor.patch`")]
    static RELEASES: LazyLock<[Version; SDKS.len()]> = LazyLock::new(|| {
        SDKS.map(|images| {
            let image = images.builder.parse::<Reference>().expect("a pinned SDK image reference");
            Version::parse(image.tag().expect("a pinned image's tag")).expect("a pinned image's release")
        })
    });
    fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }
    fn held(repo: &str, text: &str) -> Option<String> {
        let within = Path::new(text).strip_prefix(repo).ok().and_then(Path::to_str)?;
        join_within("", within).ok().filter(|path| !path.is_empty())
    }
    fn evaluation<'snap>(image: &'static str, files: BTreeMap<&'snap str, &'snap [u8]>, root: &str, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'snap> {
        Evaluation { image, files, folder: in_repository(root), command: iter::chain(["sh".to_owned(), "-c".to_owned(), format!("{ENVIRONMENT}\n{script}"), "sh".to_owned()], arguments).collect() }
    }
    let project = normalize(project);
    let located = Path::new(&project).ancestors().skip(1).find_map(|above| package_files.get_key_value(&join(above.to_str()?, "global.json")));
    let (root, global) = match located {
        Some((path, bytes)) => {
            let text = str::from_utf8(bytes).map_err(|source| EcosystemError::Text { input: Input::File(PathBuf::from(path)), source })?;
            let decoded = jsonc_parser::parse_to_serde_value::<Global>(text.strip_prefix('\u{feff}').unwrap_or(text), &STRICT);
            let Global { sdk } = decoded.map_err(|source| EcosystemError::Global { path: PathBuf::from(path), source })?;
            (folder(path), sdk.map(|sdk| (path.as_str(), sdk)))
        }
        None => ("", None),
    };
    package_files.contains_key(&project).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(root) })?;
    let band = |version: &Version| (version.major, version.minor, version.patch / 100);
    let [newest, ..] = SDKS;
    let images = match global {
        None => Ok(newest),
        Some((path, Sdk { version: Some(wanted), roll_forward, allow_prerelease })) => {
            let roll = roll_forward.unwrap_or(RollForward::Patch);
            let target = band(&wanted);
            iter::zip(SDKS, RELEASES.iter())
                .filter(|&(_, release)| {
                    (allow_prerelease.unwrap_or(true) || release.pre.is_empty())
                        && release.cmp_precedence(&wanted).is_ge()
                        && match roll {
                            RollForward::Disable => *release == wanted,
                            RollForward::Patch | RollForward::LatestPatch => band(release) == target,
                            RollForward::Feature | RollForward::LatestFeature => (release.major, release.minor) == (wanted.major, wanted.minor),
                            RollForward::Minor | RollForward::LatestMinor => release.major == wanted.major,
                            RollForward::Major | RollForward::LatestMajor => true,
                        }
                })
                .max_by_key(|&(_, release)| {
                    let exact = *release == wanted;
                    match roll {
                        RollForward::Disable | RollForward::Patch => (exact, Reverse((0, 0, 0)), release),
                        RollForward::Feature | RollForward::Minor | RollForward::Major => (exact, Reverse(band(release)), release),
                        RollForward::LatestPatch | RollForward::LatestFeature | RollForward::LatestMinor | RollForward::LatestMajor => (false, Reverse((0, 0, 0)), release),
                    }
                })
                .map(|(images, _)| images)
                .ok_or_else(|| EcosystemError::Unrolled { path: PathBuf::from(path), version: wanted, roll })
        }
        Some((path, Sdk { version: None, roll_forward, allow_prerelease })) => match roll_forward.unwrap_or(RollForward::LatestMajor) {
            RollForward::LatestMajor => iter::zip(SDKS, RELEASES.iter())
                .filter(|&(_, release)| allow_prerelease.unwrap_or(true) || release.pre.is_empty())
                .max_by(|&(_, left), &(_, right)| left.cmp_precedence(right))
                .map(|(images, _)| images)
                .ok_or_else(|| EcosystemError::Unversioned { path: PathBuf::from(path), roll: RollForward::LatestMajor }),
            roll @ (RollForward::Disable
            | RollForward::Patch
            | RollForward::LatestPatch
            | RollForward::Feature
            | RollForward::LatestFeature
            | RollForward::Minor
            | RollForward::LatestMinor
            | RollForward::Major) => Err(EcosystemError::Unversioned { path: PathBuf::from(path), roll }),
        },
    }?;
    let evaluated = package_files.iter().filter(|(path, _)| is_msbuild(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let repo = in_repository("");
    let projects = {
        let printed = run(evaluation(images.builder, evaluated.clone(), root, RESTORE, [in_repository(&project)])).await?;
        let Graph { restore } = decode(&printed).map_err(|source| EcosystemError::Json { input: Input::Graph(PathBuf::from(&project)), source })?;
        restore
            .into_iter()
            .map(|(key, IgnoredAny)| held(&repo, &key).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(key.into_owned()), root: PathBuf::from(root) }))
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    projects.contains(&project).then_some(()).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(root) })?;
    let sources = projects.iter().map(|member| folder(member).to_owned()).collect::<BTreeSet<_>>();
    let ancestors = sources.iter().flat_map(|path| Path::new(path).ancestors()).collect::<BTreeSet<_>>();
    let (hosted, candidates): (BTreeSet<_>, BTreeSet<_>) =
        evaluated.keys().copied().filter(|path| !projects.contains(*path)).partition(|path| is_host(path) && ancestors.contains(Path::new(folder(path))));
    let locks = projects
        .iter()
        .flat_map(|member| {
            let name = Path::new(member).file_stem().and_then(std::ffi::OsStr::to_str);
            iter::chain([join(folder(member), "packages.lock.json")], name.map(|name| join(folder(member), &format!("packages.{name}.lock.json"))))
        })
        .filter(|path| package_files.contains_key(path));
    let imported = if candidates.is_empty() {
        BTreeSet::new()
    } else {
        let printed = run(evaluation(images.builder, evaluated, root, PREPROCESS, projects.iter().map(|member| in_repository(member)))).await?;
        let text = str::from_utf8(&printed).map_err(|source| EcosystemError::Text { input: Input::Preprocessed(PathBuf::from(root)), source })?;
        imports(text).filter_map(|line| held(&repo, line)).filter(|path| candidates.contains(path.as_str())).collect()
    };
    let files = hosted.into_iter().map(str::to_owned).chain(imported).chain(locks).collect();
    Ok(BuildInputs { root: root.to_owned(), files, manifests: projects, sources, placeholders: BTreeSet::new(), installed: true, images })
}

// --- [STEPS]

pub(crate) fn steps(Workspace { folder, member, .. }: Workspace<'_>, custom: bool) -> Steps {
    const OUT: &str = "/out";
    const PACKAGES: &[&str] = &["/root/.nuget/packages"];
    let output = if custom { in_repository(folder) } else { OUT.to_owned() };
    let project = quote(member);
    Steps {
        native: true,
        prelude: Some("ARG TARGETARCH".to_owned()),
        install: Some(cached(PACKAGES, &format!("dotnet restore {project} -a $TARGETARCH{}", if custom { "" } else { " -p:SelfContained=true" }))),
        mounts: PACKAGES,
        build: Some(format!("dotnet publish {project} -a $TARGETARCH --self-contained -o {OUT}")),
        output: output.clone(),
        runtime: packaged(&output),
        ..
    }
}
