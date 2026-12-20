use core::iter;
use core::ops::ControlFlow;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use cargo_util_schemas::lockfile::{TomlLockfile, TomlLockfilePackageId, TomlLockfileSourceId};
use cargo_util_schemas::manifest::PackageName;
use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_with::{As, BorrowCow, serde_as};
use zirbana_document::{Refusal, Rule};

use crate::ImageError;
use crate::closure::{Closure, DEBIAN, Images, Input, spell_path};

// --- [MODELS] --------------------------------------------------------------------------

struct Local<'text> {
    name: Cow<'text, str>,
    version: Cow<'text, str>,
    dependencies: Vec<(Cow<'text, str>, Option<Cow<'text, str>>)>,
}

struct Record<'text> {
    name: Option<&'text str> = None,
    version: Option<&'text str> = None,
    source: bool = false,
    checksum: bool = false,
    dependencies: Option<Vec<(Cow<'text, str>, Option<Cow<'text, str>>)>> = None,
}

enum LockState<'text> {
    Header { versioned: bool },
    Fields(Record<'text>),
    Dependencies(Record<'text>),
}

#[derive(Deserialize)]
struct Manifest<'text> {
    #[serde(borrow)]
    package: Option<Package<'text>>,
    #[serde(borrow)]
    lib: Option<Target<'text>>,
    #[serde(default, borrow)]
    bin: Vec<Target<'text>>,
    #[serde(default, borrow)]
    example: Vec<Target<'text>>,
    #[serde(default, borrow)]
    test: Vec<Target<'text>>,
    #[serde(default, borrow)]
    bench: Vec<Target<'text>>,
}

#[derive(Deserialize)]
struct Package<'text> {
    #[serde(default, borrow, deserialize_with = "package_name")]
    name: Option<Cow<'text, str>>,
}

#[serde_as]
#[derive(Deserialize)]
struct Target<'text> {
    #[serde(borrow)]
    #[serde_as(as = "Option<BorrowCow>")]
    name: Option<Cow<'text, str>>,
    #[serde(borrow)]
    #[serde_as(as = "Option<BorrowCow>")]
    path: Option<Cow<'text, str>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const LOCKED: [&str; 2] = ["Cargo.toml", "Cargo.lock"];
pub(super) const ABOVE: [&str; 4] = ["rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];

fn package_name<'text, D>(deserializer: D) -> Result<Option<Cow<'text, str>>, D::Error>
where D: Deserializer<'text> {
    As::<Option<BorrowCow>>::deserialize(deserializer)?.map(|name| PackageName::new(name).map(PackageName::into_inner).map_err(de::Error::custom)).transpose()
}

pub(crate) fn read(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ImageError> {
    const PIN: Images = Images { build: "public.ecr.aws/docker/library/rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819", run: DEBIAN, manager: None };
    fn canonical_lock(text: &str) -> Option<Vec<Local<'_>>> {
        fn quoted(raw: &str) -> Option<&str> { raw.strip_prefix('"')?.strip_suffix('"').filter(|inner| inner.bytes().all(|byte| !byte.is_ascii_control() && byte != b'"' && byte != b'\\')) }
        fn valid_source<'text>(seen: &mut HashSet<&'text str>, raw: &'text str) -> bool { seen.contains(raw) || (TomlLockfileSourceId::new(raw.to_owned()).is_ok() && seen.insert(raw)) }
        fn commit<'text>(mut locals: Vec<Local<'text>>, record: Record<'text>) -> Option<Vec<Local<'text>>> {
            let (name, version) = record.name.zip(record.version)?;
            locals.extend((!record.source).then(|| Local { name: Cow::Borrowed(name), version: Cow::Borrowed(version), dependencies: record.dependencies.unwrap_or_default() }));
            Some(locals)
        }
        let comment = |line: &str| line.starts_with('#') && line.bytes().all(|byte| byte == b'\t' || !byte.is_ascii_control());
        let (locals, _, end) = text.lines().try_fold((Vec::new(), HashSet::new(), LockState::Header { versioned: false }), |(locals, mut sources, state), line| match state {
            LockState::Header { versioned } => match line {
                note if note.is_empty() || comment(note) => Some((locals, sources, LockState::Header { versioned })),
                "[[package]]" => Some((locals, sources, LockState::Fields(Record { .. }))),
                _ => match line.strip_prefix("version = ") {
                    Some(value) if !versioned && matches!(value.as_bytes(), [b'0'] | [b'1'..=b'9', ..]) && value.as_bytes().iter().all(u8::is_ascii_digit) && value.parse::<u32>().is_ok() =>
                        Some((locals, sources, LockState::Header { versioned: true })),
                    _ => None,
                },
            },
            LockState::Fields(mut record) => match line {
                note if note.is_empty() || comment(note) => Some((locals, sources, LockState::Fields(record))),
                "[[package]]" => commit(locals, record).map(|locals| (locals, sources, LockState::Fields(Record { .. }))),
                "dependencies = [" if record.dependencies.is_none() => {
                    record.dependencies = Some(Vec::new());
                    Some((locals, sources, LockState::Dependencies(record)))
                }
                _ => match line.split_once(" = ") {
                    Some(("name", value)) if record.name.is_none() => quoted(value).map(|name| (locals, sources, LockState::Fields(Record { name: Some(name), ..record }))),
                    Some(("version", value)) if record.version.is_none() => quoted(value).map(|version| (locals, sources, LockState::Fields(Record { version: Some(version), ..record }))),
                    Some(("source", value)) if !record.source => quoted(value).filter(|src| valid_source(&mut sources, src)).map(|_| {
                        record.dependencies.iter_mut().for_each(Vec::clear);
                        (locals, sources, LockState::Fields(Record { source: true, ..record }))
                    }),
                    Some(("checksum", value)) if !record.checksum => quoted(value).map(|_| (locals, sources, LockState::Fields(Record { checksum: true, ..record }))),
                    _ => None,
                },
            },
            LockState::Dependencies(mut record) => match line {
                "]" => Some((locals, sources, LockState::Fields(record))),
                _ => {
                    let item = line.strip_prefix(' ')?.strip_suffix(',').and_then(quoted)?;
                    let mut parts = item.splitn(3, ' ');
                    let name = parts.next()?;
                    let version = parts.next();
                    match parts.next() {
                        Some(raw) => raw.strip_prefix('(')?.strip_suffix(')').filter(|src| valid_source(&mut sources, src)).map(|_| (locals, sources, LockState::Dependencies(record))),
                        None => {
                            record.dependencies.iter_mut().for_each(|deps| deps.extend((!record.source).then(|| (Cow::Borrowed(name), version.map(Cow::Borrowed)))));
                            Some((locals, sources, LockState::Dependencies(record)))
                        }
                    }
                }
            },
        })?;
        match end {
            LockState::Header { versioned: _ } => Some(locals),
            LockState::Fields(record) => commit(locals, record),
            LockState::Dependencies(_) => None,
        }
    }
    fn entries<'local, 'text>((first, rest): &(&'local Local<'text>, Vec<&'local Local<'text>>)) -> impl Iterator<Item = &'local Local<'text>> { iter::once(*first).chain(rest.iter().copied()) }
    let folder = match folder.to_str().map(|text| text.strip_prefix("./").unwrap_or(text)) {
        Some(text) if !text.starts_with('/') && !text.ends_with('/') && !text.contains("//") && !text.split('/').any(|part| part == ".") => Cow::Borrowed(text),
        _ => Cow::Owned(spell_path(folder)),
    };
    let (lockfile, lock_bytes) = iter::successors((!folder.is_empty()).then_some(folder.as_ref()), |above| above.rsplit_once('/').map(|(parent, _)| parent))
        .try_fold(String::new(), |mut candidate, above| {
            candidate.clear();
            candidate.reserve(above.len() + "/Cargo.lock".len());
            candidate.push_str(above);
            candidate.push_str("/Cargo.lock");
            snapshot.get_key_value(candidate.as_str()).map_or(ControlFlow::Continue(candidate), ControlFlow::Break)
        })
        .break_value()
        .or_else(|| snapshot.get_key_value("Cargo.lock"))
        .ok_or_else(|| ImageError::Unlocked { folder: PathBuf::from(folder.as_ref()), lockfile: "Cargo.lock" })?;
    let root = lockfile.rsplit_once('/').map_or("", |(above, _)| above);
    let locals = match core::str::from_utf8(lock_bytes).ok().and_then(canonical_lock) {
        Some(locals) => locals,
        None => {
            let lock = toml::from_slice::<TomlLockfile>(lock_bytes).map_err(|source| ImageError::Toml { input: Input::File(PathBuf::from(lockfile)), source: Box::new(source) })?;
            lock.package
                .into_iter()
                .flatten()
                .filter(|package| package.source.is_none())
                .map(|package| Local {
                    name: Cow::Owned(package.name),
                    version: Cow::Owned(package.version),
                    dependencies: package
                        .dependencies
                        .into_iter()
                        .flatten()
                        .filter_map(|TomlLockfilePackageId { name, version, source }| source.is_none().then(|| (Cow::Owned(name), version.map(Cow::Owned))))
                        .collect(),
                })
                .collect()
        }
    };
    let by_name = locals.iter().fold(HashMap::<&str, (&Local<'_>, Vec<&Local<'_>>)>::with_capacity(locals.len()), |mut index, package| {
        match index.entry(package.name.as_ref()) {
            Entry::Vacant(slot) => _ = slot.insert((package, Vec::new())),
            Entry::Occupied(mut slot) => slot.get_mut().1.push(package),
        }
        index
    });
    let crates = snapshot
        .iter()
        .filter(|(path, _)| *path == "Cargo.toml" || path.ends_with("/Cargo.toml"))
        .map(|(path, bytes)| {
            let manifest = toml::from_slice::<Manifest<'_>>(bytes).map_err(|source| ImageError::Toml { input: Input::File(path.into()), source: Box::new(source) })?;
            let targets = iter::chain(&manifest.lib, [&manifest.bin, &manifest.example, &manifest.test, &manifest.bench].into_iter().flatten());
            let refused = targets.filter_map(|target| target.name.as_deref()).find(|name| name.contains('\0')).map(str::to_owned);
            match refused {
                Some(named) => Err(ImageError::Named { path: path.into(), source: Box::new(Refusal::Value { rule: Rule::Text, found: named }) }),
                None => {
                    let matched = manifest.package.as_ref().and_then(|pkg| pkg.name.as_deref()).and_then(|name| by_name.get_key_value(name)).map(|(&name, _)| name);
                    Ok(matched.map(|name| {
                        let at = path.rsplit_once('/').map_or("", |(dir, _)| dir);
                        let library = manifest.lib.as_ref().map_or(manifest.bin.is_empty(), |target| target.path.is_none());
                        let declared = [("src/bin", manifest.bin), ("examples", manifest.example), ("tests", manifest.test), ("benches", manifest.bench)]
                            .into_iter()
                            .flat_map(|(kind, list)| {
                                list.into_iter().filter_map(move |Target { name: named, path: explicit }| match (named, explicit) {
                                    (Some(named), None) => Some((kind, named)),
                                    (Some(_) | None, Some(_)) | (None, None) => None,
                                })
                            })
                            .collect::<Vec<_>>();
                        (path.as_str(), at, name, library, declared)
                    }))
                }
            }
        })
        .filter_map(Result::transpose)
        .collect::<Result<Vec<_>, _>>()?;
    let app = crates
        .iter()
        .find(|&&(_, at, _, _, _)| at == folder.as_ref())
        .map(|&(_, _, name, _, _)| name)
        .ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(folder.as_ref()), root: PathBuf::from(root) })?;
    let mut linked = HashSet::with_capacity(locals.len());
    linked.insert(app);
    let mut pending = vec![app];
    iter::from_fn(|| {
        let current = pending.pop()?;
        pending.extend(
            by_name
                .get(current)
                .into_iter()
                .flat_map(entries)
                .flat_map(|package| &package.dependencies)
                .filter_map(|(dep_name, dep_version)| {
                    let (&target, slots) = by_name.get_key_value(dep_name.as_ref())?;
                    dep_version.as_deref().is_none_or(|stated| entries(slots).any(|held| held.version == stated)).then_some(target)
                })
                .filter(|&target| linked.insert(target)),
        );
        Some(())
    })
    .for_each(drop);
    let (manifests, sources, stubs) = crates.into_iter().fold((BTreeSet::new(), BTreeSet::new(), BTreeSet::new()), |(mut manifests, mut sources, mut stubs), (path, at, name, library, declared)| {
        manifests.extend((at != root).then(|| path.to_owned()));
        if linked.contains(name) {
            sources.insert(at.to_owned());
        } else {
            stubs.extend(library.then(|| match at {
                "" => "src/lib.rs".to_owned(),
                dir => format!("{dir}/src/lib.rs"),
            }));
            stubs.extend(declared.into_iter().map(|(kind, named)| match at {
                "" => format!("{kind}/{named}.rs"),
                dir => format!("{dir}/{kind}/{named}.rs"),
            }));
        }
        (manifests, sources, stubs)
    });
    let files = {
        let ancestors = iter::successors(Some(root), |above| (!above.is_empty()).then(|| above.rsplit_once('/').map_or("", |(parent, _)| parent)));
        let probes = iter::chain(LOCKED.into_iter().map(|name| (root, name)), ancestors.flat_map(|above| ABOVE.into_iter().map(move |name| (above, name))));
        probes
            .fold((String::new(), BTreeSet::new()), |(mut candidate, mut files), (above, name)| {
                let held = match above {
                    "" => snapshot.contains_key(name).then(|| name.to_owned()),
                    dir => {
                        candidate.clear();
                        candidate.reserve(dir.len() + 1 + name.len());
                        candidate.push_str(dir);
                        candidate.push('/');
                        candidate.push_str(name);
                        snapshot.contains_key(candidate.as_str()).then(|| candidate.clone())
                    }
                };
                files.extend(held);
                (candidate, files)
            })
            .1
    };
    Ok(Closure { root: root.to_owned(), files, manifests, sources, stubs, installed: true, images: PIN })
}
