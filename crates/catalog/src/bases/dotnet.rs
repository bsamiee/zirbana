use core::cmp::Reverse;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jsonc_parser::ParseOptions;
use jsonc_parser::errors::ParseError;
use semver::Version;
use serde::Deserialize;
use serde::de::{Error as _, IgnoredAny};
use serde_with::{DefaultOnNull, DisplayFromStr, serde_as};

use super::closure::{Closure, ClosureError, Evaluation, Images, inside, joined, nearest};
use super::recipe::repo;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "camelCase")]
pub enum Roll {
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

#[serde_as]
#[derive(Deserialize)]
struct Global {
    #[serde_as(as = "DefaultOnNull")]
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
    roll_forward: Option<Roll>,
}

#[derive(Deserialize)]
struct Graph {
    #[expect(clippy::zero_sized_map_values, reason = "The restore graph is read for its keys alone, each value skipped as it decodes")]
    restore: BTreeMap<String, IgnoredAny>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read<E>(project: &str, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    const SDKS: [Images; 2] = [
        Images {
            version: [11, 0, 100],
            build: "mcr.microsoft.com/dotnet/sdk:11.0.100@sha256:2794448a07118a6eaf00f29ab5d2bf44928517ce5ff86505a63a69230374f599",
            run: "mcr.microsoft.com/dotnet/runtime-deps:11.0.0@sha256:b392cb6e185b0c02cd8066b8b3b2e78d58f7cc15ba5d52ea3e2bfe8f3c0060f9",
            manager: None,
        },
        Images {
            version: [10, 0, 404],
            build: "mcr.microsoft.com/dotnet/sdk:10.0.404@sha256:8c6edfb26c85153f236d26efebd9ad349aec403583f343f201ee67838b23658d",
            run: "mcr.microsoft.com/dotnet/runtime-deps:10.0.15@sha256:e6702e45635272155c2aa35568bcbdb975595c0afa73e2656a973d0a87703282",
            manager: None,
        },
    ];
    const HOST: [&str; 5] = ["global.json", "NuGet.Config", "NuGet.config", "nuget.config", "Directory.Build.rsp"];
    const IMPORTED: [&str; 3] = ["props", "targets", "projitems"];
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
    let folder = |path: &str| Path::new(path).parent().into_iter().collect::<PathBuf>().display().to_string();
    let project = joined("", project)?;
    let (root, global) = match nearest(&folder(&project), "global.json", snapshot) {
        Some(root) => {
            let path = inside(&root, "global.json");
            let text = String::from_utf8_lossy(&snapshot[&path]);
            let decoded = jsonc_parser::parse_to_serde_value::<Global>(text.strip_prefix('\u{feff}').unwrap_or(&text), &STRICT);
            let Global { sdk } = decoded.map_err(|source| ClosureError::Global { path: path.clone(), source })?;
            (root, Some((path, sdk)))
        }
        None => (String::new(), None),
    };
    snapshot.contains_key(&project).then_some(()).ok_or_else(|| ClosureError::Unlisted { folder: project.clone(), root: root.clone() })?;
    let rolled = |path: String, stated: Version, roll: Roll| {
        let pinned = |Images { version: [major, minor, patch], build: _, run: _, manager: _ }: &Images| Version::new(*major, *minor, *patch);
        let banded = |version: &Version| [version.major, version.minor, version.patch / 100];
        let (shared, preferred, lowest) = match roll {
            Roll::Disable => (None, true, false),
            Roll::Patch => (Some(3), true, false),
            Roll::LatestPatch => (Some(3), false, false),
            Roll::Feature => (Some(2), false, true),
            Roll::LatestFeature => (Some(2), false, false),
            Roll::Minor => (Some(1), false, true),
            Roll::LatestMinor => (Some(1), false, false),
            Roll::Major => (Some(0), false, true),
            Roll::LatestMajor => (Some(0), false, false),
        };
        let scoped = |pin: &Version| shared.is_some_and(|kept| banded(pin).into_iter().take(kept).eq(banded(&stated).into_iter().take(kept)));
        let exact = SDKS.into_iter().find(|images| pinned(images) == stated).filter(|_| preferred);
        let admitted = SDKS.into_iter().filter(|images| scoped(&pinned(images)) && pinned(images).cmp_precedence(&stated).is_ge());
        let best = admitted.max_by_key(|images| (lowest.then(|| Reverse(banded(&pinned(images)))), images.version));
        exact.or(best).ok_or(ClosureError::Unrolled { path, version: stated, roll })
    };
    let [newest, ..] = SDKS;
    let images = match global {
        None => newest,
        Some((path, Sdk { version: Some(version), roll_forward })) => rolled(path, version, roll_forward.unwrap_or(Roll::Patch))?,
        Some((path, Sdk { version: None, roll_forward })) => match roll_forward.unwrap_or(Roll::LatestMajor) {
            Roll::LatestMajor => newest,
            Roll::Disable | Roll::Patch | Roll::LatestPatch | Roll::Feature | Roll::LatestFeature | Roll::Minor | Roll::LatestMinor | Roll::Major =>
                return Err(ClosureError::Global { path, source: ParseError::missing_field("version") }.into()),
        },
    };
    let msbuild = |path: &Path| {
        let kind = path.extension().is_some_and(|extension| extension.as_encoded_bytes().ends_with(b"proj") || IMPORTED.iter().any(|imported| extension == *imported));
        kind || path.file_name().is_some_and(|name| HOST.iter().any(|host| name == *host))
    };
    let evaluated = snapshot.iter().filter(|(path, _)| msbuild(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let evaluation = |script: &str, arguments: Vec<String>| Evaluation {
        image: images.build,
        files: evaluated.clone(),
        workdir: repo(&root),
        command: iter::chain(["sh", "-c", script, "sh"].map(str::to_owned), arguments).collect(),
    };
    let script = "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json -nologo -verbosity:quiet >&2 && cat /tmp/graph.json";
    let printed = run(evaluation(script, vec![repo(&project)])).await?;
    let graph = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&printed));
    let Graph { restore } = graph.map_err(|source| ClosureError::Json { path: format!("the restore graph of {project}"), source })?;
    let held = |text: &str| text.strip_prefix(&repo("")).and_then(|rest| rest.strip_prefix('/')).map(str::to_owned);
    let projects = restore.into_keys().map(|key| held(&key).ok_or_else(|| ClosureError::Unlisted { folder: key, root: root.clone() })).collect::<Result<BTreeSet<_>, _>>()?;
    let each = projects.iter().map(|member| repo(member)).collect();
    let preprocessed = run(evaluation("for project; do dotnet msbuild \"$project\" -preprocess -nologo || exit; done", each)).await?;
    let preprocessed = String::from_utf8_lossy(&preprocessed);
    let imported = preprocessed.lines().filter_map(|line| held(line.trim())).filter(|path| evaluated.contains_key(path.as_str()) && !projects.contains(path));
    let folders = projects.iter().map(|member| folder(member)).collect::<BTreeSet<_>>();
    let hosted = folders.iter().flat_map(|at| Path::new(at).ancestors()).flat_map(|above| HOST.map(|name| above.join(name).display().to_string()));
    let files = imported.chain(hosted.filter(|host| snapshot.contains_key(host))).collect();
    Ok(Closure { root, files, manifests: projects, sources: folders, stubs: BTreeSet::new(), images })
}
