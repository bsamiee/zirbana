use core::ops::Bound;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, NormalizeError, Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use bollard::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nodejs_semver::Version;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Platform, Sha256Digest};
use tokio::{sync, task};
use validated::Validated;
use zirbana_docker::At;
use zirbana_docker::archive::Entry;
use zirbana_docker::command::{Captured, ExecLimits, Temporary};
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::{Project, labels};
use zirbana_document::application::source::{Base, Crate, Dotnet, Package};

use crate::acquisition::{Image, spell_platform};
use crate::error::{Call, ImageError};
use crate::recipe::{REPO, quote};

static_toml::static_toml! {
    #[static_toml(auto_doc = false)]
    pub(crate) const IMAGES = include_toml!("images.toml");
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum PackageManagerField {
    #[display("devEngines.packageManager")]
    DevEngines,
    #[display("packageManager")]
    PackageManager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Tool {
    #[display("Node")]
    Node,
    #[display("pnpm")]
    Pnpm,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const DEBIAN: &str = IMAGES.debian;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Closure {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub stubs: BTreeSet<String>,
    pub installed: bool,
    pub images: Images,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Images {
    pub build: &'static str,
    pub run: &'static str,
    pub manager: Option<Version>,
}

#[derive(Debug)]
pub struct Evaluation<'snapshot> {
    pub image: &'snapshot str,
    pub files: BTreeMap<&'snapshot str, &'snapshot [u8]>,
    pub workdir: String,
    pub command: Vec<String>,
}

#[derive(Debug)]
pub struct Evaluator {
    cache: PathBuf,
    active: Mutex<BTreeMap<String, Weak<sync::Mutex<()>>>>,
}

impl Evaluation<'_> {
    #[must_use]
    #[expect(clippy::expect_used, reason = "RFC 8785 bytes of text alone under keys a map holds once: `serde_jcs` refuses only a number it cannot write and a repeated key")]
    pub fn key(&self, platform: &Platform) -> String {
        let Self { image, files, workdir, command } = self;
        let files = files.iter().map(|(&path, bytes)| (path, hex::encode(Hash::hash(bytes)))).collect::<BTreeMap<_, _>>();
        let hashed = (image, files, workdir, command, platform);
        hex::encode(Hash::hash(&serde_jcs::to_vec(&hashed).expect("an evaluation's key over text alone")))
    }
}

#[derive(Debug, derive_more::Display)]
pub enum Input {
    #[display("{}", _0.display())]
    File(PathBuf),
    #[display("`uv workspace list` of the workspace at `{}`", _0.display())]
    Members(PathBuf),
    #[display("`uv export --package {package}` of the workspace at `{}`", root.display())]
    Export { package: String, root: PathBuf },
    #[display("the restore graph of {}", _0.display())]
    Graph(PathBuf),
    #[display("`msbuild -preprocess` of the projects under `{}`", _0.display())]
    Preprocessed(PathBuf),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read<E>(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ImageError> {
    match base {
        Base::Node(Package { folder, build: _, cache: _, env: _ }) => Ok(node::read(folder, snapshot)?),
        Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }) => Ok(rust::read(folder, snapshot)?),
        Base::Python(Package { folder, build: _, cache: _, env: _ }) => python::read(folder, snapshot, run).await,
        Base::Dotnet(Dotnet { project, build: _, cache: _, env: _ }) => dotnet::read(project, snapshot, run).await,
    }
}

pub(crate) fn reads(path: &Path, directory: bool) -> bool {
    path.file_name().and_then(std::ffi::OsStr::to_str).is_some_and(|name| {
        name == node::PATCHES
            || (!directory
                && (node::FILES.contains(&name)
                    || python::FILES.contains(&name)
                    || rust::LOCKED.contains(&name)
                    || rust::ABOVE.iter().any(|file| path.ends_with(file))
                    || path.to_str().is_some_and(dotnet::msbuild)))
    })
}

pub(crate) fn spell_path(path: &Path) -> String { path.components().filter(|&part| part != Component::CurDir).collect::<PathBuf>().display().to_string() }

pub(crate) fn join_within(from: &str, relative: &str) -> Result<String, ImageError> {
    let path = Path::new(from).join(relative).components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
    match path.normalize_lexically() {
        Ok(normal) if normal.is_relative() => Ok(normal.display().to_string()),
        Ok(_) | Err(NormalizeError { .. }) => Err(ImageError::Escapes { path }),
    }
}

pub(crate) fn join(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(crate) fn find_root<'snapshot>(folder: &Path, lockfile: &'static str, snapshot: &'snapshot BTreeMap<String, Vec<u8>>) -> Result<(String, String, &'snapshot [u8]), ImageError> {
    let folder = spell_path(folder);
    let (root, lock) = Path::new(&folder)
        .ancestors()
        .find_map(|root| snapshot.get(root.join(lockfile).to_str()?).map(|lock| (root.display().to_string(), lock.as_slice())))
        .ok_or_else(|| ImageError::Unlocked { folder: PathBuf::from(&folder), lockfile })?;
    Ok((root, folder, lock))
}

pub(crate) fn find_present(root: &str, names: &[&str], snapshot: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let held = |path: &String| {
        let below = format!("{path}/");
        let first = snapshot.range::<str, _>((Bound::Included(below.as_str()), Bound::Unbounded)).next();
        snapshot.contains_key(path) || first.is_some_and(|(key, _)| key.starts_with(&below))
    };
    names.iter().map(|name| join(root, name)).filter(held).collect()
}

fn reach<N, I, E>(start: N, mut edges: impl FnMut(&N) -> Result<I, E>) -> Result<BTreeSet<N>, E>
where
    N: Ord + Clone,
    I: IntoIterator<Item = N>,
{
    let mut seen = BTreeSet::from([start.clone()]);
    let mut pending = vec![start];
    while let Some(node) = pending.pop() {
        pending.extend(edges(&node)?.into_iter().filter(|target| seen.insert(target.clone())));
    }
    Ok(seen)
}

impl Evaluator {
    #[must_use]
    pub fn new(cache: PathBuf) -> Self { Self { cache, active: Mutex::default() } }

    fn reading(&self, key: &str) -> Arc<sync::Mutex<()>> {
        let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        active.retain(|_, slot| slot.strong_count() != 0);
        let slot = active.entry(key.to_owned()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(sync::Mutex::new(()));
            *slot = Arc::downgrade(&lock);
            lock
        })
    }

    pub async fn prune(&self, now: Timestamp, retention: SignedDuration) -> Result<usize, ImageError> {
        let mut entries = match fs_err::tokio::read_dir(&self.cache).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            entries => entries?,
        };
        let mut removed = 0;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let Some(key) = name.to_str().filter(|key| key.parse::<Sha256Digest>().is_ok()) else { continue };
            let active = self.reading(key);
            let Ok(_owner) = active.try_lock() else { continue };
            let modified = match entry.metadata().await {
                Ok(metadata) if metadata.is_file() => metadata.modified()?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                other => {
                    other?;
                    continue;
                }
            };
            let path = entry.path();
            let modified = Timestamp::try_from(modified).map_err(|source| ImageError::Modified { file: path.clone(), source })?;
            if now.duration_since(modified) > retention {
                match fs_err::tokio::remove_file(path).await {
                    Ok(()) => removed += 1,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(removed)
    }

    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>) -> Result<Vec<u8>, NEVec<ImageError>> {
        let reference = evaluation.image.parse::<Reference>().map_err(|source| ImageError::Reference { image: evaluation.image.to_owned(), source })?;
        let digest = reference.digest().ok_or_else(|| ImageError::EvaluationPin { reference: Box::new(reference.clone()) })?;
        let pinned = Image::pinned(&reference, Call::Manifest { reference: reference.whole() }.digest(digest.to_owned())?, None);
        let key = evaluation.key(platform);
        let stored = self.cache.join(&key);
        let evaluating = self.reading(&key).lock_owned().await;
        match fs_err::tokio::read(&stored).await {
            Ok(held) => Ok(held),
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => {
                let Evaluation { image, files, workdir, command } = evaluation;
                let image_id = pinned.acquire_for(docker, platform).await?.id;
                let host_config = HostConfig { network_mode: Some("none".to_owned()), log_config: Some(HostConfigLogConfig { typ: Some("none".to_owned()), config: None }), ..HostConfig::default() };
                let body = ContainerCreateBody {
                    image: Some(image_id.to_string()),
                    cmd: Some(command.clone()),
                    working_dir: Some(workdir),
                    labels: Some(labels(&Project::Helper)),
                    host_config: Some(host_config),
                    ..ContainerCreateBody::default()
                };
                let container = Temporary::create(docker, body, Some(spell_platform(platform))).await.map_err(ImageError::from)?;
                let result = async {
                    let paths = files.into_iter().map(|(path, content)| (format!("{REPO}/{path}"), content)).collect::<Vec<_>>();
                    let entries = paths.iter().map(|(path, content)| Entry { path, content, mode: 0o644, .. });
                    docker.put_files(container.id(), "/", entries).await?;
                    let Captured { stdout, stderr, status } = container.run(ExecLimits { .. }).await?;
                    match status {
                        0 => Ok(stdout),
                        status => Err(ImageError::Exited {
                            at: At::Container(image.to_owned()),
                            command: command.iter().map(String::as_str).map(quote).join(" "),
                            status,
                            said: String::from_utf8_lossy_owned(stderr),
                        }),
                    }
                }
                .await;
                let closed = container.close().await.map_err(ImageError::from);
                let printed = Validated::from(result).map2(Validated::from(closed), |stdout, ()| stdout).ok()?;
                let published = task::spawn_blocking(move || {
                    let _evaluating = evaluating;
                    zirbana_files::replace(&stored, 0o644, printed.as_slice())?;
                    Ok::<_, io::Error>(printed)
                })
                .await
                .map_err(io::Error::other)
                .and_then(core::convert::identity)
                .map_err(ImageError::from)?;
                Ok(published)
            }
            Err(failed) => Err(ImageError::from(failed).into()),
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod dotnet;

pub(crate) mod node;

pub(crate) mod python;

pub(crate) mod rust;
