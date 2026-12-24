pub(super) mod pnpm;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use nodejs_semver::{Range, Version, VersionParts};
use oci_spec::distribution::Reference;
use serde::Deserialize;

use crate::definition::{Steps, Workspace, cache_mount, hash, packaged};
use crate::ecosystems::{BuildInputs, EcosystemError, IMAGES, Input, Tool, decode, in_repository, join};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum OnFail {
    Ignore,
    Warn,
    Error,
    Download,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(default)]
    engines: Engines,
    #[serde(default)]
    dev_engines: DevEngines,
    package_manager: Option<String>,
    pnpm: Option<pnpm::Workspace>,
}

impl Manifest {
    fn read(path: String, manifests: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Self)>, EcosystemError> {
        match manifests.get(&path).map(|bytes| decode(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))) {
            Some(Ok(manifest)) => Ok(Some((path, manifest))),
            Some(Err(source)) => Err(EcosystemError::malformed(Input::File(PathBuf::from(path)), source)),
            None => Ok(None),
        }
    }
}

#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DevEngines {
    package_manager: Option<Declared>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Declared {
    One(Engine),
    Many(Vec<Engine>),
}

impl Declared {
    fn select(self, manager: &str) -> Option<(String, Option<String>, OnFail)> {
        let (engine, fallback) = match self {
            Self::One(engine) => (Some(engine), OnFail::Download),
            Self::Many(engines) => {
                let last = engines.len().saturating_sub(1);
                let index = engines.iter().position(|engine| engine.name == manager).unwrap_or(0);
                (engines.into_iter().nth(index), if index == last { OnFail::Error } else { OnFail::Ignore })
            }
        };
        engine.map(|Engine { name, version, on_fail }| (name, version, on_fail.unwrap_or(fallback)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Engine {
    name: String,
    version: Option<String>,
    on_fail: Option<OnFail>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn image(stated: Option<(String, Range)>) -> Result<&'static str, EcosystemError> {
    const NODE: [&str; 4] = [IMAGES.node_27, IMAGES.node_26, IMAGES.node_24, IMAGES.node_22];
    static RELEASES: LazyLock<[(Option<Version>, &str); NODE.len()]> = LazyLock::new(|| {
        NODE.map(|image| {
            let reference = image.parse::<Reference>().ok();
            (reference.as_ref().and_then(Reference::tag).and_then(|tag| tag.strip_suffix("-trixie-slim")).and_then(exact), image)
        })
    });
    let [newest, ..] = NODE;
    let Some((path, range)) = stated else { return Ok(newest) };
    let satisfying = RELEASES.iter().find_map(|(release, image)| range.satisfies(release.as_ref()?).then_some(*image));
    satisfying.ok_or_else(|| EcosystemError::Unsatisfied { path: PathBuf::from(path), tool: Tool::Node, range: Box::new(range) })
}

fn exact(text: &str) -> Option<Version> {
    let version = Version::parse(text).ok()?;
    if version.build().is_empty() {
        return Some(version);
    }
    let VersionParts { major, minor, patch, pre_release, build: _ } = version.into_parts();
    Some(Version::new(major, minor, patch, pre_release, Vec::new()))
}

pub(crate) fn steps(Workspace { folder, member, root }: Workspace<'_>, inputs: &BuildInputs) -> Result<Steps, shlex::QuoteError> {
    const NPM: &str = "/root/.npm";
    const OUT: &str = "/out";
    const STORE: &str = "/store";
    let filter = if member.is_empty() { ".".to_owned() } else { shlex::try_quote(&format!("./{member}"))?.into_owned() };
    let standalone = member.is_empty() && !inputs.files.contains(&join(&inputs.root, "pnpm-workspace.yaml"));
    let package = if standalone { "pnpm prune --prod".to_owned() } else { format!("pnpm --filter {filter} --prod deploy {OUT}") };
    let prelude = inputs.images.package_manager.as_ref().map(|manager| {
        let mount = cache_mount(NPM, &hash(inputs.images.builder.as_bytes()), false);
        format!("ENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project\nRUN {mount} npm install --global pnpm@{manager}")
    });
    Ok(Steps {
        lockfile_only: true,
        prelude,
        install: Some(format!("pnpm fetch --prefer-offline --store-dir {STORE}")),
        prepare: Some(format!("pnpm install --prefer-offline --frozen-lockfile --store-dir {STORE}")),
        stores: &[STORE],
        build: Some(format!("pnpm --filter {filter} run --if-present build")),
        package: Some(format!("{package} --prefer-offline --store-dir {STORE}")),
        output: in_repository(folder),
        runtime: packaged(if standalone { root } else { OUT }),
        ..
    })
}
