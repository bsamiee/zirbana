//! The closure of a `node` app, read from its pnpm workspace's lockfile and manifests with no program run (DESIGN 09.1, "An app's paths").

use std::collections::{BTreeMap, BTreeSet};

use nodejs_semver::{Range, Version};
use serde::Deserialize;

use super::closure::{Closure, ClosureError, Images, inside, joined, present, reached, rooted};

/// One document of `pnpm-lock.yaml`: pnpm 12 writes its own version's document before the workspace's, each with `importers`.
#[derive(Deserialize)]
struct Lock {
    #[serde(default)]
    importers: BTreeMap<String, Importer>,
}

/// A workspace project of the lockfile, by its folder from the lockfile's, with each dependency it resolves.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Importer {
    #[serde(default)]
    dependencies: BTreeMap<String, Resolved>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, Resolved>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, Resolved>,
}

/// A dependency as the lockfile resolves it: `link:<folder>` from its importer's for a `workspace:` one.
#[derive(Deserialize)]
struct Resolved {
    version: String,
}

/// The fields of a `package.json` that state a toolchain.
#[derive(Deserialize)]
struct Stated {
    #[serde(default)]
    engines: Engines,
}

/// A package's `engines`: the range of Node versions it runs on.
#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

/// The closure of the pnpm package at `folder`, read from its workspace's lockfile, on the newest Node the package's `engines.node` or its
/// workspace's admits.
pub(super) fn read(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ClosureError> {
    // The images of each Node line in support on 2026-11-25, newest first, on ECR Public at Docker Hub's digests of `node:<version>-slim`, each
    // installing pnpm 12.23.0 (`regctl image digest`, both platforms, 2026-11-25).
    const PINS: [Images; 3] = [
        Images {
            version: [26, 13, 1],
            build: "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5",
            run: "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5",
            manager: Some("12.23.0"),
        },
        Images {
            version: [24, 22, 3],
            build: "public.ecr.aws/docker/library/node:24.22.3-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530",
            run: "public.ecr.aws/docker/library/node:24.22.3-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530",
            manager: Some("12.23.0"),
        },
        Images {
            version: [22, 23, 5],
            build: "public.ecr.aws/docker/library/node:22.23.5-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb",
            run: "public.ecr.aws/docker/library/node:22.23.5-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb",
            manager: Some("12.23.0"),
        },
    ];
    // Each root file of pnpm's ecosystem, from its workspace's root: `pnpm fetch` reads the first six, and a TypeScript build the last two.
    const PNPM: [&str; 9] = ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", "patches", "tsconfig.json", "tsconfig.base.json"];
    let (root, folder) = rooted(folder, "pnpm-lock.yaml", snapshot)?;
    let path = inside(&root, "pnpm-lock.yaml");
    let documents = serde_saphyr::from_slice_multiple::<Lock>(&snapshot[&path]).map_err(|source| ClosureError::Yaml { path, source: Box::new(source) })?;
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    for (importer, Importer { dependencies, dev_dependencies, optional_dependencies }) in documents.into_iter().flat_map(|lock| lock.importers) {
        let at = joined(&root, &importer)?;
        let links = [dependencies, dev_dependencies, optional_dependencies].into_iter().flatten().filter_map(|(_, Resolved { version })| version.strip_prefix("link:").map(|link| joined(&at, link)));
        let links = links.collect::<Result<Vec<_>, _>>()?;
        edges.entry(at).or_default().extend(links);
    }
    edges.contains_key(&folder).then_some(()).ok_or_else(|| ClosureError::Unlisted { folder: folder.clone(), root: root.clone() })?;
    let engines = |manifest: String| match snapshot.get(&manifest).map(|bytes| serde_path_to_error::deserialize::<_, Stated>(&mut serde_json::Deserializer::from_slice(bytes))) {
        Some(Ok(Stated { engines: Engines { node } })) => Ok(node.map(|range| (manifest, range))),
        Some(Err(source)) => Err(ClosureError::Json { path: manifest, source }),
        None => Ok(None),
    };
    let stated = [inside(&folder, "package.json"), inside(&root, "package.json")].into_iter().map(engines).find_map(Result::transpose).transpose()?;
    let [newest, ..] = PINS;
    let admits = |range: &Range, Images { version: [major, minor, patch], build: _, run: _, manager: _ }: &Images| range.satisfies(&Version::new(*major, *minor, *patch, Vec::new(), Vec::new()));
    let images = match stated {
        Some((manifest, range)) => PINS.into_iter().filter(|pin| admits(&range, pin)).max_by_key(|pin| pin.version).ok_or(ClosureError::Unpinned { path: manifest, range })?,
        None => newest,
    };
    let manifests = edges.keys().filter(|member| **member != root).map(|member| inside(member, "package.json")).collect();
    let (files, sources) = (present(&root, &PNPM, snapshot), reached(folder, &edges));
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), images })
}
