use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use serde::Deserialize;

use crate::ecosystems::evaluation::{self, Evaluation};
use crate::ecosystems::{BaseImages, BuildInputs, EcosystemError, IMAGES, Images, Input, find_present, find_root, in_repository, join, join_within};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
const LOCK: &str = "uv.lock";
const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];
pub(in crate::ecosystems) const FILES: [&str; 5] = [MANIFEST, LOCK, VERSIONS[0], VERSIONS[1], "uv.toml"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Deserialize)]
struct Pylock<'input> {
    #[serde(default, borrow)]
    packages: Vec<Locked<'input>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Locked<'input> {
    Directory {
        #[serde(borrow)]
        directory: Located<'input>,
    },
    Archive {
        #[serde(borrow)]
        archive: Located<'input>,
    },
    Sdist {
        #[serde(borrow)]
        sdist: Located<'input>,
        #[serde(default, borrow)]
        wheels: Vec<Located<'input>>,
    },
    Wheels {
        #[serde(borrow)]
        wheels: NEVec<Located<'input>>,
    },
}

impl<'input> Locked<'input> {
    fn paths(self) -> impl Iterator<Item = Cow<'input, str>> {
        let (single, wheels) = match self {
            Self::Directory { directory } | Self::Archive { archive: directory } => (Some(directory), Vec::new()),
            Self::Sdist { sdist, wheels } => (Some(sdist), wheels),
            Self::Wheels { wheels } => (None, Vec::from(wheels)),
        };
        iter::chain(single, wheels).map(|located| located.path)
    }
}

#[derive(Deserialize)]
struct Located<'input> {
    #[serde(borrow)]
    path: Cow<'input, str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(in crate::ecosystems) async fn build_inputs<E>(
    folder: &Path,
    package_files: &BTreeMap<String, Vec<u8>>,
    stated: Option<&BaseImages>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E>
where
    E: From<EcosystemError>,
{
    const SCRIPT: &str = r#"uv workspace list --paths > "$tmp/members"
cat "$tmp/members"
if grep -Fxq -- "$1" "$tmp/members"; then
    uv export --package "$2" --frozen --no-dev --no-hashes --only-emit-local --format pylock.toml > "$tmp/pylock.toml"
    emit "$tmp/pylock.toml"
fi"#;
    let images = Images::new(stated, || Ok::<_, EcosystemError>((IMAGES.uv, IMAGES.debian)))?;
    let (root, folder, _) = find_root(folder, LOCK, package_files)?;
    let unlisted = || EcosystemError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) };
    let pyproject = join(&folder, MANIFEST);
    let data = package_files.get(&pyproject).ok_or_else(unlisted)?;
    let Pyproject { project: Project { name } } = toml::from_slice(data).map_err(|source| EcosystemError::malformed(Input::File(pyproject.into()), source))?;
    let version = Path::new(&folder)
        .ancestors()
        .take_while(|above| above.starts_with(&root))
        .flat_map(|above| VERSIONS.map(|file| above.join(file)))
        .find_map(|path| path.to_str().filter(|&path| package_files.contains_key(path)).map(str::to_owned));
    let files = iter::chain(find_present(&root, &FILES, package_files), version).collect::<BTreeSet<_>>();
    let prefix = join(&root, "");
    let read = package_files
        .range(prefix.clone()..)
        .take_while(|(path, _)| path.starts_with(&prefix))
        .filter(|(path, _)| files.contains(*path) || Path::new(path).ends_with(MANIFEST))
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
        .collect::<BTreeMap<_, _>>();
    let base = in_repository(&root);
    let printed = run(evaluation::paired(&images.builder, read, base.clone(), SCRIPT, [in_repository(&folder), name.clone()])).await?;
    let (listed, exported) = evaluation::decode_pair(&printed);
    let members = {
        let listing = str::from_utf8(listed).map_err(|source| EcosystemError::malformed(Input::Members(PathBuf::from(&root)), source))?;
        listing
            .lines()
            .map(|line| {
                let within = Path::new(line).strip_prefix(&base).ok().and_then(Path::to_str).ok_or_else(|| EcosystemError::Outside { path: PathBuf::from(line) })?;
                join_within("", within).map(|relative| if relative.is_empty() { root.clone() } else { join(&root, &relative) })
            })
            .collect::<Result<BTreeSet<_>, _>>()?
    };
    members.contains(&folder).then_some(()).ok_or_else(unlisted)?;
    let export = || Input::Export { package: name.clone(), root: PathBuf::from(&root) };
    let pylock = exported.ok_or_else(|| EcosystemError::malformed(export(), "uv produced no export"))?;
    let Pylock { packages } = toml::from_slice(pylock).map_err(|source| EcosystemError::malformed(export(), source))?;
    let mut sources = packages.into_iter().flat_map(Locked::paths).map(|path| join_within(&root, &path)).collect::<Result<BTreeSet<_>, _>>()?;
    let installed = !sources.insert(folder);
    let manifests = members.into_iter().filter(|member| member != &root).map(|member| join(&member, MANIFEST)).collect();
    Ok(BuildInputs { root, files, manifests, sources, placeholders: BTreeSet::new(), installed, images })
}
