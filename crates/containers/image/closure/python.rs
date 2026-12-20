use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use serde::Deserialize;
use serde_with::serde_as;
use zirbana_document::wire::Text;

use crate::closure::{Closure, DEBIAN, Evaluation, Images, Input, find_present, find_root, join, join_within};
use crate::error::ImageError;
use crate::recipe::in_repo;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
}

#[serde_as]
#[derive(Deserialize)]
struct Project {
    #[serde_as(deserialize_as = "Text")]
    name: String,
}

#[derive(Deserialize)]
struct Pylock {
    #[serde(default)]
    packages: Vec<Locked>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Locked {
    Directory { directory: Located },
    Archive { archive: Located },
    Sdist {
        sdist: Located,
        #[serde(default)]
        wheels: Vec<Located>,
    },
    Wheels { wheels: NEVec<Located> },
}

impl Locked {
    fn paths(self) -> impl Iterator<Item = String> {
        let (single, wheels) = match self {
            Self::Directory { directory } | Self::Archive { archive: directory } => (Some(directory), Vec::new()),
            Self::Sdist { sdist, wheels } => (Some(sdist), wheels),
            Self::Wheels { wheels } => (None, Vec::from(wheels)),
        };
        iter::chain(single, wheels).map(|located| located.path)
    }
}

#[derive(Deserialize)]
struct Located {
    path: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
const LOCK: &str = "uv.lock";
const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];
pub(super) const FILES: [&str; 5] = [MANIFEST, LOCK, VERSIONS[0], VERSIONS[1], "uv.toml"];

pub(crate) async fn read<E>(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ImageError> {
    const PIN: Images = Images { build: crate::closure::IMAGES.uv, run: DEBIAN, manager: None };
    let (root, folder, _) = find_root(folder, LOCK, snapshot)?;
    let unlisted = || ImageError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) };
    let pyproject = join(&folder, MANIFEST);
    let stated = snapshot.get(&pyproject).ok_or_else(unlisted)?;
    let version = Path::new(&folder)
        .ancestors()
        .take_while(|above| above.starts_with(&root))
        .flat_map(|above| VERSIONS.map(|name| above.join(name)))
        .find_map(|path| path.to_str().filter(|&path| snapshot.contains_key(path)).map(str::to_owned));
    let files = iter::chain(find_present(&root, &FILES, snapshot), version).collect::<BTreeSet<_>>();
    let manifest = |path: &Path| path.starts_with(&root) && path.ends_with(MANIFEST);
    let read = snapshot.iter().filter(|(path, _)| files.contains(*path) || manifest(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let evaluate = |inputs, command: &[&str]| Evaluation { image: PIN.build, files: inputs, workdir: in_repo(&root), command: command.iter().copied().map(str::to_owned).collect() };
    let members = {
        let listed = run(evaluate(read.clone(), &["uv", "workspace", "list", "--paths"])).await?;
        let base = in_repo(&root);
        let listing = str::from_utf8(&listed).map_err(|source| ImageError::Text { input: Input::Members(PathBuf::from(&root)), source })?;
        listing
            .lines()
            .map(|line| {
                let within = Path::new(line).strip_prefix(&base).ok().and_then(Path::to_str).ok_or_else(|| ImageError::Escapes { path: PathBuf::from(line) })?;
                join_within("", within).map(|relative| if relative.is_empty() { root.clone() } else { join(&root, &relative) })
            })
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    members.contains(&folder).then_some(()).ok_or_else(unlisted)?;
    let decoded = toml::from_slice(stated).map_err(|source| ImageError::Toml { input: Input::File(pyproject.into()), source: Box::new(source) });
    let Pyproject { project: Project { name } } = decoded?;
    let pylock = run(evaluate(read, &["uv", "export", "--package", &name, "--frozen", "--no-hashes", "--only-emit-local", "--format", "pylock.toml"])).await?;
    let export = Input::Export { package: name, root: PathBuf::from(&root) };
    let Pylock { packages } = toml::from_slice(&pylock).map_err(|source| ImageError::Toml { input: export, source: Box::new(source) })?;
    let mut sources = packages.into_iter().flat_map(Locked::paths).map(|path| join_within(&root, &path)).collect::<Result<BTreeSet<_>, _>>()?;
    let installed = !sources.insert(folder);
    let manifests = members.into_iter().filter(|member| member != &root).map(|member| join(&member, MANIFEST)).collect();
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), installed, images: PIN })
}
