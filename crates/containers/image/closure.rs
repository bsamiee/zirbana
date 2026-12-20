use core::iter;
use core::ops::Bound;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, NormalizeError, Path, PathBuf};

use bollard::body_full;
use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ContainerWaitResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions, UploadToContainerOptions};
use futures::TryStreamExt;
use hmac_sha256::Hash;
use itertools::Itertools;
use nodejs_semver::Version;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use tokio::task;
use validated::Validated;
use zirbana_docker::archive::archived;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::error::At;
use zirbana_docker::project::{Project, labels};
use zirbana_docker::rollout::{discarded, warned};
use zirbana_document::application::source::{Base, Crate, Dotnet, Package};

use crate::acquisition::{Image, spell_platform};
use crate::recipe::{REPO, quote};
use crate::error::{Call, ImageError};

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

pub async fn read_closure<E>(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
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
                    || python::VERSIONS.contains(&name)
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

pub(crate) fn reach<N>(start: &N, edges: &BTreeMap<N, BTreeSet<N>>) -> BTreeSet<N>
where N: Ord + Clone {
    let mut seen = BTreeSet::from([start]);
    let mut pending = vec![start];
    iter::from_fn(|| {
        let folder = pending.pop()?;
        pending.extend(edges.get(folder).into_iter().flatten().filter(|&target| seen.insert(target)));
        Some(folder.clone())
    })
    .collect()
}

pub async fn evaluate(docker: &Docker, cache: &Path, platform: &Platform, evaluation: Evaluation<'_>) -> Result<Vec<u8>, NEVec<ImageError>> {
    let reference = evaluation.image.parse::<Reference>().map_err(|source| ImageError::Reference { image: evaluation.image.to_owned(), source })?;
    let digest = reference.digest().ok_or_else(|| ImageError::EvaluationPin { reference: reference.clone() })?;
    let pinned = Image::pinned(&reference, Call::Manifest { reference: reference.whole() }.digest(digest.to_owned())?, None);
    let stored = cache.join(evaluation.key(platform));
    match fs_err::tokio::read(&stored).await {
        Ok(held) => Ok(held),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => {
            let Evaluation { image, files, workdir, command } = evaluation;
            let archive = archived(files.into_iter().map(|(path, bytes)| (Path::new(REPO).join(path), 0o644, 0, 0, bytes))).map_err(ImageError::from)?;
            let image_id = pinned.acquire_for(docker, platform).await?.id;
            let host_config = HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("none".to_owned()), config: None }), ..HostConfig::default() };
            let body = ContainerCreateBody {
                image: Some(image_id.to_string()),
                cmd: Some(command.clone()),
                working_dir: Some(workdir),
                labels: Some(labels(&Project::Helper)),
                host_config: Some(host_config),
                ..ContainerCreateBody::default()
            };
            let options = CreateContainerOptions { name: None, platform: spell_platform(platform) };
            let ContainerCreateResponse { id, warnings } = docker.create_container(Some(options), body).await.map_err(ImageError::from)?;
            warned(&id, warnings);
            let accumulate = async |(mut printed, mut said): (Vec<u8>, Vec<u8>), part| {
                match part {
                    LogOutput::StdOut { message } => printed.extend_from_slice(&message),
                    LogOutput::StdErr { message } => said.extend_from_slice(&message),
                    LogOutput::StdIn { message: _ } | LogOutput::Console { message: _ } => {}
                }
                Ok((printed, said))
            };
            let contained = async {
                let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
                docker.upload_to_container(&id, Some(root), body_full(archive.into())).await?;
                let attached = AttachContainerOptions { stream: true, stdout: true, stderr: true, ..AttachContainerOptions::default() };
                let AttachContainerResults { output, input: _ } = docker.attach_container(&id, Some(attached)).await?;
                docker.start_container(&id, None).await?;
                let (printed, said) = output.try_fold((Vec::new(), Vec::new()), accumulate).await?;
                let code = match docker.wait_container(&id, None).try_next().await {
                    Ok(Some(ContainerWaitResponse { status_code, error: _ })) => Ok(status_code),
                    Err(Error::DockerContainerWaitError { error: _, code }) => Ok(code),
                    Ok(None) => Err(ImageError::Unanswered { subject: id.clone() }),
                    Err(failed) => Err(failed.into()),
                }?;
                if code == 0 {
                    Ok(printed)
                } else {
                    let line = command.iter().map(String::as_str).map(quote).join(" ");
                    Err(ImageError::Exited { at: At::Container(image.to_owned()), command: line, status: code, said: String::from_utf8_lossy_owned(said) })
                }
            };
            let printed = Validated::from(contained.await).map2(Validated::from(discarded(docker, &id).await.map_err(ImageError::from)), |stdout, ()| stdout).ok()?;
            let writing = task::spawn_blocking(move || -> Result<Vec<u8>, ImageError> {
                zirbana_docker::download::staged(&stored, 0o644, printed.as_slice())?;
                Ok(printed)
            });
            Ok(writing.await.map_err(io::Error::from).map_err(ImageError::from)??)
        }
        Err(failed) => Err(ImageError::from(failed).into()),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod dotnet;

pub(crate) mod node;

pub(crate) mod python;

pub(crate) mod rust;
