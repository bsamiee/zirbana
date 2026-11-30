use core::cmp::Reverse;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf, StripPrefixError};

use jsonc_parser::ParseOptions;
use oci_spec::distribution::Reference;
use semver::Version;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{DefaultOnNull, DisplayFromStr, serde_as};

use crate::ImageError;
use crate::closure::{Closure, Evaluation, Images, Input, find_above, join, spell_path};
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

#[derive(Clone, Copy)]
enum Kept {
    Sdk,
    Band,
    Minor,
    Major,
    Nothing,
}

#[derive(Clone, Copy)]
enum Pick {
    Stated,
    Lowest,
    Latest,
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
    roll_forward: Option<RollForward>,
}

#[derive(Deserialize)]
struct Graph {
    #[expect(clippy::zero_sized_map_values, reason = "The restore graph is read for its keys alone, each value skipped as it decodes")]
    restore: BTreeMap<String, IgnoredAny>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let project = spell_path(project);
    let (root, global) = match find_above(&folder(&project), "global.json", snapshot) {
        Some(root) => {
            let path = join(&root, "global.json");
            let text = str::from_utf8(&snapshot[&path]).map_err(|source| ImageError::Text { input: Input::File(PathBuf::from(&path)), source })?;
            let decoded = jsonc_parser::parse_to_serde_value::<Global>(text.strip_prefix('\u{feff}').unwrap_or(text), &STRICT);
            let Global { sdk } = decoded.map_err(|source| ImageError::Global { path: PathBuf::from(&path), source })?;
            (root, Some((PathBuf::from(path), sdk)))
        }
        None => (String::new(), None),
    };
    snapshot.contains_key(&project).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(&project), root: PathBuf::from(&root) })?;
    #[expect(clippy::expect_used, reason = "Each pinned SDK image is a reference whose tag opens with its release's `major.minor.patch`")]
    let pinned = |images: &Images| {
        let reference = images.build.parse::<Reference>().expect("a pinned image's reference");
        let Version { major, minor, patch, pre: _, build: _ } = reference.tag().map(Version::parse).expect("a pinned image's tag").expect("a pinned image's release");
        Version::new(major, minor, patch)
    };
    let rolled = |path: PathBuf, wanted: Version, roll: RollForward| {
        let banded = |version: &Version| (version.major, version.minor, version.patch / 100);
        let (kept, pick) = match roll {
            RollForward::Disable => (Kept::Sdk, Pick::Stated),
            RollForward::Patch => (Kept::Band, Pick::Stated),
            RollForward::LatestPatch => (Kept::Band, Pick::Latest),
            RollForward::Feature => (Kept::Minor, Pick::Lowest),
            RollForward::LatestFeature => (Kept::Minor, Pick::Latest),
            RollForward::Minor => (Kept::Major, Pick::Lowest),
            RollForward::LatestMinor => (Kept::Major, Pick::Latest),
            RollForward::Major => (Kept::Nothing, Pick::Lowest),
            RollForward::LatestMajor => (Kept::Nothing, Pick::Latest),
        };
        let holds = |pin: &Version| match kept {
            Kept::Sdk => *pin == wanted,
            Kept::Band => banded(pin) == banded(&wanted),
            Kept::Minor => (pin.major, pin.minor) == (wanted.major, wanted.minor),
            Kept::Major => pin.major == wanted.major,
            Kept::Nothing => true,
        };
        let admitted = SDKS.into_iter().filter(|images| holds(&pinned(images)) && pinned(images).cmp_precedence(&wanted).is_ge());
        let chosen = match pick {
            Pick::Stated => SDKS.into_iter().find(|images| pinned(images) == wanted).or_else(|| admitted.max_by_key(pinned)),
            Pick::Lowest => admitted.max_by_key(|images| (Reverse(banded(&pinned(images))), pinned(images))),
            Pick::Latest => admitted.max_by_key(pinned),
        };
        chosen.ok_or(ImageError::Unrolled { path, version: wanted, roll })
    };
    let [newest, ..] = SDKS;
    let images = match global {
        None => newest,
        Some((path, Sdk { version: Some(version), roll_forward })) => rolled(path, version, roll_forward.unwrap_or(RollForward::Patch))?,
        Some((path, Sdk { version: None, roll_forward })) => match roll_forward.unwrap_or(RollForward::LatestMajor) {
            RollForward::LatestMajor => newest,
            roll @ (RollForward::Disable
            | RollForward::Patch
            | RollForward::LatestPatch
            | RollForward::Feature
            | RollForward::LatestFeature
            | RollForward::Minor
            | RollForward::LatestMinor
            | RollForward::Major) => return Err(ImageError::Unversioned { path, roll }.into()),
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
        workdir: in_repo(&root),
        command: iter::chain(["sh", "-c", script, "sh"].map(str::to_owned), arguments).collect(),
    };
    let script = "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json -nologo -verbosity:quiet >&2 && cat /tmp/graph.json";
    let printed = run(evaluation(script, vec![in_repo(&project)])).await?;
    let graph = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&printed));
    let Graph { restore } = graph.map_err(|source| ImageError::Json { input: Input::Graph(PathBuf::from(&project)), source })?;
    let held = |text: &str| Path::new(text).strip_prefix(in_repo("")).map(|path| path.display().to_string());
    let unlisted = |key: String| ImageError::Unlisted { folder: PathBuf::from(key), root: PathBuf::from(&root) };
    let projects = restore.into_keys().map(|key| held(&key).map_err(|StripPrefixError { .. }| unlisted(key))).collect::<Result<BTreeSet<_>, _>>()?;
    let each = projects.iter().map(|member| in_repo(member)).collect();
    let preprocessed = run(evaluation("for project; do dotnet msbuild \"$project\" -preprocess -nologo || exit; done", each)).await?;
    let preprocessed = str::from_utf8(&preprocessed).map_err(|source| ImageError::Text { input: Input::Preprocessed((&root).into()), source });
    let preprocessed = preprocessed?;
    let imported = preprocessed.lines().filter_map(|line| match held(line.trim()) {
        Ok(path) if evaluated.contains_key(path.as_str()) && !projects.contains(&path) => Some(path),
        Ok(_) | Err(StripPrefixError { .. }) => None,
    });
    let folders = projects.iter().map(|member| folder(member)).collect::<BTreeSet<_>>();
    let hosted = folders.iter().flat_map(|at| Path::new(at).ancestors()).flat_map(|above| HOST.map(|name| above.join(name).display().to_string()));
    let files = imported.chain(hosted.filter(|host| snapshot.contains_key(host))).collect();
    Ok(Closure { root, files, manifests: projects, sources: folders, stubs: BTreeSet::new(), installed: true, images })
}
