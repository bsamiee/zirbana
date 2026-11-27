use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jsonc_parser::ParseOptions;
use nodejs_semver::Version;
use serde::Deserialize;

use super::closure::{Closure, ClosureError, Evaluation, Images, inside, joined, nearest, within};
use super::recipe::repo;

#[derive(Default, Deserialize)]
struct Global {
    #[serde(default)]
    sdk: Sdk,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sdk {
    version: Option<Version>,
    #[serde(default)]
    roll_forward: Roll,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "camelCase")]
pub enum Roll {
    #[default]
    Patch,
    Feature,
    Minor,
    Major,
    LatestPatch,
    LatestFeature,
    LatestMinor,
    LatestMajor,
    Disable,
}

#[derive(Deserialize)]
struct Graph {
    restore: BTreeMap<String, serde_json::Value>,
}

pub(super) async fn read<E>(project: &str, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    const PINS: [Images; 2] = [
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
    const MSBUILD: [&str; 6] = ["csproj", "fsproj", "vbproj", "proj", "props", "targets"];
    const HOST: [&str; 5] = ["global.json", "NuGet.Config", "NuGet.config", "nuget.config", "Directory.Build.rsp"];
    let parent = |path: &str| {
        let mut parts = Path::new(path).components();
        parts.next_back();
        parts.as_path().display().to_string()
    };
    let project = joined("", project)?;
    let root = nearest(&parent(&project), "global.json", snapshot);
    snapshot.contains_key(&project).then_some(()).ok_or_else(|| ClosureError::Unlisted { folder: project.clone(), root: root.clone() })?;
    let rolled = |path: String, stated: Version, roll: Roll| {
        let wanted = [stated.major(), stated.minor(), stated.patch()];
        let bands = |[major, minor, patch]: [u64; 3]| [major, minor, patch / 100];
        let kept = match roll {
            Roll::Patch | Roll::LatestPatch | Roll::Disable => 3,
            Roll::Feature | Roll::LatestFeature => 2,
            Roll::Minor | Roll::LatestMinor => 1,
            Roll::Major | Roll::LatestMajor => 0,
        };
        let admitted = PINS.into_iter().filter(|pin| pin.version >= wanted && bands(pin.version).iter().take(kept).eq(bands(wanted).iter().take(kept))).collect::<Vec<_>>();
        let lowest = admitted.iter().map(|pin| bands(pin.version)).min();
        let newest = |taken: &dyn Fn(&Images) -> bool| admitted.iter().copied().filter(|pin| taken(pin)).max_by_key(|pin| pin.version);
        let chosen = match roll {
            Roll::Disable => admitted.iter().copied().find(|pin| pin.version == wanted),
            Roll::Patch | Roll::LatestPatch | Roll::LatestFeature | Roll::LatestMinor | Roll::LatestMajor => newest(&|_| true),
            Roll::Feature | Roll::Minor | Roll::Major => newest(&|pin| Some(bands(pin.version)) == lowest),
        };
        chosen.ok_or(ClosureError::Unrolled { path, version: stated, roll })
    };
    let [newest, ..] = PINS;
    let global = inside(&root, "global.json");
    let stated = snapshot.get(&global).map(|bytes| jsonc_parser::parse_to_serde_value::<Global>(&String::from_utf8_lossy(bytes), &ParseOptions::default()));
    let images = match stated.transpose().map_err(|source| ClosureError::Global { path: global.clone(), source })? {
        Some(Global { sdk: Sdk { version: Some(stated), roll_forward } }) => rolled(global, stated, roll_forward)?,
        Some(Global { sdk: Sdk { version: None, roll_forward: _ } }) | None => newest,
    };
    let evaluated =
        |path: &Path| path.extension().is_some_and(|extension| MSBUILD.iter().any(|msbuild| extension == *msbuild)) || path.file_name().is_some_and(|name| HOST.iter().any(|host| name == *host));
    let read = snapshot.iter().filter(|(path, _)| evaluated(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let shell = |script: &str, arguments: Vec<String>| iter::chain(["sh", "-c", script, "sh"].map(str::to_owned), arguments).collect();
    let evaluation = |command| Evaluation { image: images.build, files: read.clone(), workdir: repo(&root), command };
    let script = "dotnet msbuild \"$1\" -target:GenerateRestoreGraphFile -property:RestoreGraphOutputPath=/tmp/graph.json -nologo -verbosity:quiet >&2 && cat /tmp/graph.json";
    let printed = run(evaluation(shell(script, vec![within(&project, &root)]))).await?;
    let graph = format!("the restore graph of {project}");
    let Graph { restore } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&printed)).map_err(|source| ClosureError::Json { path: graph, source })?;
    let held = |text: &str| text.strip_prefix(&repo("")).and_then(|held| held.strip_prefix('/')).map(str::to_owned);
    let projects = restore.into_keys().map(|key| held(&key).ok_or_else(|| ClosureError::Unlisted { folder: key, root: root.clone() })).collect::<Result<BTreeSet<_>, _>>()?;
    let each = projects.iter().map(|member| within(member, &root)).collect();
    let preprocessed = run(evaluation(shell("for project; do dotnet msbuild \"$project\" -preprocess -nologo || exit; done", each))).await?;
    let preprocessed = String::from_utf8_lossy(&preprocessed);
    let imported = preprocessed.lines().filter_map(|line| held(line.trim())).filter(|imported| read.contains_key(imported.as_str()) && !projects.contains(imported));
    let folders = projects.iter().map(|member| parent(member)).collect::<BTreeSet<_>>();
    let hosted = folders.iter().flat_map(|at| Path::new(at).ancestors()).flat_map(|above| HOST.map(|name| inside(&above.display().to_string(), name)));
    let files = imported.chain(hosted.filter(|host| snapshot.contains_key(host))).collect();
    Ok(Closure { root, files, manifests: projects, sources: folders, stubs: BTreeSet::new(), images })
}
