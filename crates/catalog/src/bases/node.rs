use std::collections::{BTreeMap, BTreeSet};

use nodejs_semver::{Range, SemverError, Version, VersionParts};
use serde::de::{DeserializeOwned, Error as _, IgnoredAny, Unexpected};
use serde::{Deserialize, Deserializer};

use super::closure::{Closure, ClosureError, Images, inside, joined, present, reached, rooted};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Lock {
    #[serde(default)]
    importers: BTreeMap<String, Importer>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Importer {
    dependencies: BTreeMap<String, Resolved>,
    dev_dependencies: BTreeMap<String, Resolved>,
    optional_dependencies: BTreeMap<String, Resolved>,
}

#[derive(Deserialize)]
struct Resolved {
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest<M> {
    #[serde(default)]
    engines: Engines,
    package_manager: Option<M>,
}

#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

struct Pnpm(Version);

impl<'de> Deserialize<'de> for Pnpm {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let stated = String::deserialize(deserializer)?;
        match stated.strip_prefix("pnpm@").map(Version::parse) {
            Some(Ok(version)) => {
                let VersionParts { major, minor, patch, pre_release, build: _ } = version.into_parts();
                Ok(Self(Version::new(major, minor, patch, pre_release, Vec::new())))
            }
            Some(Err(SemverError)) | None => Err(D::Error::invalid_value(Unexpected::Str(&stated), &"`pnpm@` and an exact version")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ClosureError> {
    const NODE: [([u64; 3], &str); 3] = [
        ([26, 13, 1], "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5"),
        ([24, 22, 3], "public.ecr.aws/docker/library/node:24.22.3-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530"),
        ([22, 23, 5], "public.ecr.aws/docker/library/node:22.23.5-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb"),
    ];
    const PNPM: (u64, u64, u64) = (12, 23, 0);
    const FILES: [&str; 9] = ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", "patches", "tsconfig.json", "tsconfig.base.json"];
    fn manifest<M>(path: String, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Manifest<M>)>, ClosureError>
    where M: DeserializeOwned {
        match snapshot.get(&path).map(|bytes| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes))) {
            Some(Ok(manifest)) => Ok(Some((path, manifest))),
            Some(Err(source)) => Err(ClosureError::Json { path, source }),
            None => Ok(None),
        }
    }
    let (root, folder) = rooted(folder, "pnpm-lock.yaml", snapshot)?;
    let lockfile = inside(&root, "pnpm-lock.yaml");
    let documents = serde_saphyr::from_slice_multiple::<Lock>(&snapshot[&lockfile]).map_err(|source| ClosureError::Yaml { path: lockfile, source: Box::new(source) })?;
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    for (importer, Importer { dependencies, dev_dependencies, optional_dependencies }) in documents.into_iter().flat_map(|lock| lock.importers) {
        let at = joined(&root, &importer)?;
        let links = [dependencies, dev_dependencies, optional_dependencies].into_iter().flatten().filter_map(|(_, Resolved { version })| version.strip_prefix("link:").map(|link| joined(&at, link)));
        let links = links.collect::<Result<Vec<_>, _>>()?;
        edges.entry(at).or_default().extend(links);
    }
    edges.contains_key(&folder).then_some(()).ok_or_else(|| ClosureError::Unlisted { folder: folder.clone(), root: root.clone() })?;
    let own = manifest::<IgnoredAny>(inside(&folder, "package.json"), snapshot)?;
    let (stated, manager) = match manifest::<Pnpm>(inside(&root, "package.json"), snapshot)? {
        Some((path, Manifest { engines: Engines { node }, package_manager })) => (node.map(|range| (path, range)), package_manager),
        None => (None, None),
    };
    let stated = own.and_then(|(path, Manifest { engines: Engines { node }, package_manager: _ })| node.map(|range| (path, range))).or(stated);
    let [newest, ..] = NODE;
    let (version, image) = match stated {
        Some((path, range)) => NODE
            .into_iter()
            .filter(|([major, minor, patch], _)| range.satisfies(&Version::from((*major, *minor, *patch))))
            .max_by_key(|(version, _)| *version)
            .ok_or(ClosureError::Unpinned { path, range })?,
        None => newest,
    };
    let manager = manager.map_or_else(|| Version::from(PNPM), |Pnpm(named)| named);
    let images = Images { version, build: image, run: image, manager: Some(manager) };
    let manifests = edges.keys().filter(|member| **member != root).map(|member| inside(member, "package.json")).collect();
    let (files, sources) = (present(&root, &FILES, snapshot), reached(folder, &edges));
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), images })
}
