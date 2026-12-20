use core::iter;
use core::ops::{Bound, ControlFlow};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future;
use serde::Deserialize;
use serde_with::serde_as;
use zirbana_document::Text;

use crate::ImageError;
use crate::closure::{Closure, DEBIAN, Evaluation, Images, Input, join_within, spell_path};
use crate::recipe::{REPO, in_repo};

// --- [CONSTANTS] -----------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
const LOCK: &str = "uv.lock";
const VERSION: &str = ".python-version";

pub(super) const FILES: [&str; 4] = [MANIFEST, LOCK, VERSION, "uv.toml"];
pub(super) const VERSIONS: [&str; 2] = [VERSION, ".python-versions"];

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
struct Pylock<'text> {
    #[serde(default, borrow)]
    packages: Vec<Locked<'text>>,
}

#[derive(Deserialize)]
struct Locked<'text> {
    #[serde(rename = "directory", alias = "archive", borrow)]
    local: Located<'text>,
}

#[derive(Deserialize)]
struct Located<'text> {
    #[serde(borrow)]
    path: Cow<'text, str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read<E>(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ImageError> {
    const PIN: Images = Images { build: "ghcr.io/astral-sh/uv:0.14.0-trixie-slim@sha256:0b87012c8205662b20c0bd21ac93d06455e7b1d44a2c9a07ff41c02c397ce7c8", run: DEBIAN, manager: None };
    const LIST: [&str; 4] = ["uv", "workspace", "list", "--paths"];
    fn joined(dir: &str, name: &str) -> String { if dir.is_empty() { name.to_owned() } else { [dir, "/", name].concat() } }
    fn resolve_within(root: &str, relative: &str) -> Result<String, ImageError> {
        match relative {
            "" | "." | "./" => Ok(root.to_owned()),
            clean if !clean.starts_with('/') && !clean.ends_with('/') && !clean.contains("//") && !clean.split('/').any(|part| matches!(part, "." | "..")) => Ok(joined(root, clean)),
            other => join_within(root, other),
        }
    }
    let lookup = |candidate: &mut String, above: &str, name: &str| {
        let key = match above {
            "" => name,
            dir => {
                candidate.clear();
                candidate.extend([dir, "/", name]);
                candidate.as_str()
            }
        };
        snapshot.get_key_value(key).map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
    };
    let folder = match folder.to_str().map(|text| text.strip_prefix("./").unwrap_or(text)) {
        Some("" | ".") => Cow::Borrowed(""),
        Some(text) if !text.starts_with('/') && !text.ends_with('/') && !text.contains("//") && !text.split('/').any(|part| part == ".") => Cow::Borrowed(text),
        _ => Cow::Owned(spell_path(folder)),
    };
    let (root, files, manifest_name, read) = {
        let longest = FILES.into_iter().chain(VERSIONS).map(str::len).max().unwrap_or(0);
        let capacity = match folder.len() {
            0 => 0,
            len => len + 1 + longest,
        };
        let (root, lock, version, mut candidate) = iter::successors(Some(folder.as_ref()), |above| (!above.is_empty()).then(|| above.rsplit_once('/').map_or("", |(parent, _)| parent)))
            .try_fold((None, String::with_capacity(capacity)), |(version, mut candidate), above| {
                let version = version.or_else(|| VERSIONS.into_iter().find_map(|name| lookup(&mut candidate, above, name)));
                match lookup(&mut candidate, above, LOCK) {
                    Some(lock) => ControlFlow::Break((above, lock, version, candidate)),
                    None => ControlFlow::Continue((version, candidate)),
                }
            })
            .break_value()
            .ok_or_else(|| ImageError::Unlocked { folder: PathBuf::from(folder.as_ref()), lockfile: LOCK })?;
        let root_files = FILES.map(|name| match name {
            LOCK => Some(lock),
            other => lookup(&mut candidate, root, other),
        });
        let [root_manifest, other_files @ ..] = root_files;
        let version = version.filter(|&(path, _)| root_files.iter().flatten().all(|&(held, _)| held != path));
        let files = iter::chain(root_files, [version]).flatten().map(|(path, _)| path.to_owned()).collect::<BTreeSet<_>>();
        let manifest_entry = if folder.as_ref() == root { root_manifest } else { lookup(&mut candidate, &folder, MANIFEST) };
        let manifest_name = match manifest_entry.map(|(path, stated)| (path, toml::from_slice::<Pyproject>(stated))) {
            Some((_, Ok(Pyproject { project: Project { name } }))) => Ok(name),
            Some((path, Err(source))) => Err(Some((path, source))),
            None => Err(None),
        };
        let upper = (!root.is_empty()).then(|| {
            candidate.clear();
            candidate.extend([root, "/"]);
            [root, "0"].concat()
        });
        let scoped = match upper.as_deref() {
            Some(upper) => snapshot.range::<str, _>((Bound::Included(candidate.as_str()), Bound::Excluded(upper))),
            None => snapshot.range::<str, _>(..),
        };
        let read = scoped
            .filter(|(path, _)| path.strip_suffix(MANIFEST).is_some_and(|head| head.ends_with('/') || head.is_empty()))
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
            .chain(iter::chain(other_files, [version]).flatten())
            .collect::<BTreeMap<_, _>>();
        (root, files, manifest_name, read)
    };
    let workdir = in_repo(root);
    let evaluate = |inputs, directory, command: &[&str]| Evaluation { image: PIN.build, files: inputs, workdir: directory, command: command.iter().copied().map(str::to_owned).collect() };
    let (listed, exported) = match manifest_name {
        Ok(name) => {
            let listing = run(evaluate(read.clone(), workdir.clone(), &LIST));
            let exporting = run(evaluate(read, workdir, &["uv", "export", "--package", &name, "--frozen", "--no-hashes", "--only-emit-local", "--format", "pylock.toml"]));
            let (listed, pylock) = future::join(listing, exporting).await;
            (listed?, Ok((name, pylock)))
        }
        Err(failed) => (run(evaluate(read, workdir, &LIST)).await?, Err(failed)),
    };
    let (listed_folder, manifests) = {
        let listing = str::from_utf8(&listed).map_err(|source| ImageError::Text { input: Input::Members(PathBuf::from(root)), source })?;
        listing.lines().try_fold((false, BTreeSet::new()), |(found, mut manifests), line| {
            let relative = match line.strip_prefix('/').map(|rest| rest.trim_start_matches('/')).and_then(|rest| rest.strip_prefix(REPO)) {
                Some("") => Ok(""),
                Some(rest) if let Some(tail) = rest.strip_prefix('/') => Ok(match tail.trim_matches('/') {
                    "." => "",
                    other => other,
                }),
                Some(_) | None => Err(ImageError::Escapes { path: PathBuf::from(line) }),
            }?;
            manifests.extend((relative != root).then(|| joined(relative, MANIFEST)));
            Ok::<_, ImageError>((found || relative == folder.as_ref(), manifests))
        })?
    };
    drop(listed);
    let (name, pylock) = match (listed_folder, exported) {
        (false, _) | (true, Err(None)) => Err(ImageError::Unlisted { folder: PathBuf::from(folder.as_ref()), root: PathBuf::from(root) }.into()),
        (true, Err(Some((path, source)))) => Err(ImageError::Toml { input: Input::File(PathBuf::from(path)), source: Box::new(source) }.into()),
        (true, Ok((name, pylock))) => pylock.map(|bytes| (name, bytes)),
    }?;
    let Pylock { packages } = toml::from_slice(&pylock).map_err(|source| ImageError::Toml { input: Input::Export { package: name, root: PathBuf::from(root) }, source: Box::new(source) })?;
    let (installed, mut sources) = packages.into_iter().try_fold((false, BTreeSet::new()), |(installed, mut sources), Locked { local: Located { path } }| {
        let resolved = resolve_within(root, &path)?;
        let matched = installed || resolved == folder.as_ref();
        sources.insert(resolved);
        Ok::<_, ImageError>((matched, sources))
    })?;
    let root = root.to_owned();
    sources.extend((!installed).then(|| folder.into_owned()));
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), installed, images: PIN })
}
