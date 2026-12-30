use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerSummary, ExecConfig};
use bollard::query_parameters::UploadToContainerOptions;
use futures::future::{FutureExt, OptionFuture, join_all};
use jiff::Timestamp;
use oci_spec::image::Digest;
use procfs_core::{FromBufRead, process::Status};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use zirbana_registry::sha256;
use zirbana_service_manager::supervision::{Reload, Signal};

use super::{FileOwner, FileUpdate, Upload, absolute};
use crate::client::Docker;
use crate::containers::specification::ContainerSpec;
use crate::containers::{Container, Revision, State, comparison::Difference, exec::Limits, summary_id};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Namespace};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, derive_more::From)]
#[serde(transparent)]
pub struct Contents(BTreeMap<String, Option<Digest>>);

impl Contents {
    const ARCHIVE: &'static str = "/";

    pub(crate) fn declared(spec: &ContainerSpec) -> Self {
        let archive = spec.revision.iter().map(|revision| (Self::ARCHIVE.to_owned(), revision.digest.clone()));
        let files = spec.uploads.iter().map(|upload| (upload.path.clone(), sha256(upload.bytes.expose_secret())));
        Self(archive.chain(files).map(|(path, digest)| (path, Some(digest))).collect())
    }

    #[must_use]
    pub fn revision(&self) -> Option<&Digest> { self.0.get(Self::ARCHIVE)?.as_ref() }

    pub(crate) fn update(&self, spec: &ContainerSpec) -> Result<Option<Edit>, Difference> {
        let revised = match (&spec.revision, self.0.get(Self::ARCHIVE)) {
            (None, None) => Ok(None),
            (Some(Revision { digest, .. }), Some(Some(current))) if digest == current => Ok(None),
            (Some(Revision { update: Some((earlier, files)), .. }), Some(Some(current))) if earlier == current && !files.nests() => Ok(Some(files.clone())),
            (Some(_), _) | (None, Some(_)) => Err(Difference::Files),
        }?;
        let declared = Self::declared(spec).0;
        let changed = spec.uploads.iter().filter(|upload| upload.on_change.is_in_place() && self.0.get(&upload.path) != declared.get(&upload.path)).cloned().collect::<Vec<_>>();
        if revised.is_none() && changed.is_empty() {
            return Ok(None);
        }
        let paths = revised.iter().map(|_| Self::ARCHIVE).chain(changed.iter().map(|upload| upload.path.as_str())).collect::<BTreeSet<_>>();
        let later = Self(self.0.clone().into_iter().chain(declared.into_iter().filter(|(path, _)| paths.contains(path.as_str()))).collect());
        let revised = revised.unwrap_or_default();
        let uploads = revised.uploads.into_iter().chain(changed).collect();
        Ok(Some(Edit { files: FileUpdate { uploads, ..revised }, earlier: self.clone(), later }))
    }

    fn agreeing(&self, next: &Self) -> Self { Self(self.0.iter().map(|(path, digest)| (path.clone(), digest.clone().filter(|_| next.0.get(path) == Some(digest)))).collect()) }

    fn path(namespace: &Namespace) -> String { format!("/.{}", namespace.key(Label::Contents)) }

    fn record(&self, namespace: &Namespace) -> Result<Upload, DockerError> { Ok(Upload { path: Self::path(namespace), owner: FileOwner::Ids(0, 0), bytes: serde_json::to_vec(self)?.into(), .. }) }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub files: FileUpdate,
    earlier: Contents,
    later: Contents,
}

#[derive(Debug, derive_more::From)]
pub(crate) enum EditError {
    Undone(DockerError),
    #[from(skip)]
    Stranded {
        failure: DockerError,
        former: Box<ContainerSpec>,
    },
}

enum Return {
    Running,
    Stranded(Vec<Upload>),
}

enum Former {
    Beside(Upload),
    InPlace(Option<Upload>),
    Irretrievable,
}

impl Former {
    fn upload(self) -> Option<Upload> {
        match self {
            Self::Beside(file) => Some(file),
            Self::InPlace(file) => file,
            Self::Irretrievable => None,
        }
    }
}

#[derive(Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum Step {
    Change,
    Replace,
    Restore,
    Forget,
}

#[derive(Clone)]
struct Exchange {
    docker: Docker,
    started: Option<Timestamp>,
    namespace: Namespace,
    container: String,
    removals: usize,
    replaces_folders: bool,
    paths: Vec<String>,
}

impl Exchange {
    fn beside(namespace: &Namespace, path: &str, version: &str) -> String {
        let (folder, file) = path.rsplit_once('/').unwrap_or_default();
        format!("{folder}/.{namespace}.{file}.{version}")
    }

    async fn new(docker: &Docker, namespace: &Namespace, current: &Container, update: &FileUpdate) -> Result<(Self, Vec<(UploadToContainerOptions, Vec<u8>)>), DockerError> {
        let (container, FileUpdate { uploads, removed, replaces_folders }) = (current.id.clone(), update);
        let archives = docker.archives(&container, uploads.iter().map(|upload| (Self::beside(namespace, &absolute(&upload.path), "next"), upload))).await?;
        let paths = removed.iter().chain(uploads.iter().map(|upload| &upload.path)).map(|path| absolute(path)).collect();
        Ok((Self { docker: docker.clone(), started: current.started, namespace: namespace.clone(), container, removals: removed.len(), replaces_folders: *replaces_folders, paths }, archives))
    }

    async fn run(&self, step: Step) -> Result<(), DockerError> {
        let (mark, removals, replaces_folders) = (format!(".{}", self.namespace), self.removals.to_string(), self.replaces_folders.to_string());
        let command = ["sh", "-c", include_str!("exchange.sh"), "sh", step.into(), &mark, &removals, &replaces_folders];
        match self.docker.run_within(&self.namespace, &self.container, &command, &self.paths, Limits { .. }).boxed().await {
            Err(stopped) if stopped.status() == Some(409) => Err(DockerError::Stopped { container: self.container.clone() }),
            ran => ran.map(drop),
        }
    }

    async fn stage(&self, archives: Vec<(UploadToContainerOptions, Vec<u8>)>) -> Result<(), DockerError> {
        self.or_undo(self.docker.extract_each(&self.container, archives).await, async |undoing| undoing.run(Step::Forget).await).await
    }

    async fn or_undo(&self, tried: Result<(), DockerError>, undo: impl AsyncFnOnce(Self) -> Result<(), DockerError>) -> Result<(), DockerError> {
        match tried {
            Ok(()) | Err(DockerError::Fenced(_)) => tried,
            failed => DockerError::cleaned(failed, undo(Self { docker: self.docker.unfenced(), ..self.clone() }).await),
        }
    }

    // --- [EDITS]

    async fn edit(&self, reloading: Option<&ContainerSpec>, [earlier, later]: [&Contents; 2]) -> Result<(), EditError> {
        self.record(&earlier.agreeing(later)).await?;
        self.or_undo(self.run(Step::Change).await, async |undoing| undoing.record(earlier).await).await?;
        if let Some(spec) = reloading {
            match self.docker.reload(spec, &self.container).await {
                Ok(()) => (),
                Err(fenced @ DockerError::Fenced(_)) => return Err(fenced.into()),
                Err(failure) => return Err(Self { docker: self.docker.unfenced(), ..self.clone() }.undo_reload(spec, earlier, failure).await),
            }
        }
        self.run(Step::Forget).await?;
        Ok(self.record(later).await?)
    }

    async fn undo_reload(&self, spec: &ContainerSpec, earlier: &Contents, failure: DockerError) -> EditError {
        let undoing = async {
            Ok::<_, DockerError>(match self.go_back(spec).boxed().await? {
                Return::Running => {
                    self.record(earlier).await?;
                    None
                }
                Return::Stranded(uploads) => Some(uploads),
            })
        };
        match undoing.await {
            Ok(None) => EditError::Undone(failure),
            Ok(Some(uploads)) => EditError::Stranded { failure, former: Box::new(former(spec, earlier, &uploads)) },
            Err(cleanup) => EditError::Undone(DockerError::Cleanup { failure: Box::new(failure), cleanup: Box::new(cleanup) }),
        }
    }

    async fn record(&self, contents: &Contents) -> Result<(), DockerError> { self.docker.upload(&self.container, &[contents.record(&self.namespace)?]).await }

    // --- [RETURNS]

    async fn go_back(&self, spec: &ContainerSpec) -> Result<Return, DockerError> {
        match self.run(Step::Restore).await {
            Ok(()) => self.reload_former(spec).await.map(|()| Return::Running),
            Err(unrestored) if self.runs_on().await? => Err(unrestored),
            Err(_) => self.start_with_former(spec).await,
        }
    }

    async fn reload_former(&self, spec: &ContainerSpec) -> Result<(), DockerError> {
        match self.docker.reload(spec, &self.container).await {
            Err(_) if !self.runs_on().await? => self.start(spec).boxed().await,
            reloaded => reloaded,
        }
    }

    async fn runs_on(&self) -> Result<bool, DockerError> {
        let answered = self.docker.run_within(&self.namespace, &self.container, &["true"], &[""; 0], Limits { .. }).boxed().await;
        let current = self.docker.container(&self.container).await?.ok_or_else(|| DockerError::missing(&self.container))?;
        let is_present = match current.state {
            State::Running => answered.is_ok(),
            State::Paused => true,
            State::Created | State::Refused(_) | State::Restarting(_) | State::Exited(_) | State::Removing(_) | State::Dead(_) => false,
        };
        Ok(is_present && current.started == self.started)
    }

    async fn start(&self, spec: &ContainerSpec) -> Result<(), DockerError> {
        self.docker.stop(&self.container).await?;
        self.docker.launch(&self.container).await?;
        self.docker.wait_ready(spec, &self.container).await
    }

    async fn start_with_former(&self, spec: &ContainerSpec) -> Result<Return, DockerError> {
        self.docker.stop(&self.container).await?;
        let former = join_all(self.paths.iter().map(|path| self.former(path))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        if former.iter().any(|file| matches!(file, Former::Irretrievable)) {
            return Ok(Return::Stranded(former.into_iter().filter_map(Former::upload).collect()));
        }
        let beside = former.into_iter().filter_map(|file| if let Former::Beside(file) = file { Some(file) } else { None });
        self.docker.upload(&self.container, &beside.collect::<Vec<_>>()).await?;
        self.start(spec).boxed().await?;
        self.run(Step::Forget).await.map(|()| Return::Running)
    }

    async fn former(&self, path: &str) -> Result<Former, DockerError> {
        let [former, absent] = ["former", "absent"].map(|version| Self::beside(&self.namespace, path, version));
        if self.docker.file_status(&self.container, &absent).await?.is_some() {
            return Ok(Former::Irretrievable);
        }
        match self.docker.read_upload(&self.container, &former, Limits { .. }).await {
            Ok(Some(file)) => Ok(Former::Beside(Upload { path: path.to_owned(), ..file })),
            Err(DockerError::NotRegularFile { .. }) => Ok(Former::Irretrievable),
            Err(unread) => Err(unread),
            Ok(None) => match self.docker.read_upload(&self.container, path, Limits { .. }).await {
                Err(DockerError::NotRegularFile { .. }) => Ok(Former::InPlace(None)),
                file => file.map(Former::InPlace),
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn update_files(&self, namespace: &Namespace, container: &str, update: &FileUpdate) -> Result<(), DockerError> {
        let current = self.container(container).await?.ok_or_else(|| DockerError::missing(container))?;
        if !current.is_running() {
            update.removed.is_empty().ok_or_else(|| DockerError::Stopped { container: container.to_owned() })?;
            return self.upload(&current.id, &update.uploads).await;
        }
        let (exchange, archives) = Exchange::new(self, namespace, &current, update).await?;
        let updating = async move {
            exchange.stage(archives).await?;
            exchange.run(Step::Replace).await
        };
        self.finishing(Box::pin(updating)).await
    }

    pub(crate) async fn edit(&self, spec: &ContainerSpec, container: &str, Edit { files, earlier, later }: Edit) -> Result<(), EditError> {
        let reloading = files.reloads().then(|| spec.clone());
        let current = self.container(container).await?.ok_or_else(|| DockerError::missing(&spec.name))?;
        if let Some(ContainerSpec { reload: Reload::Signal(signal), .. }) = &reloading {
            self.require_signal_handler(&spec.project.namespace, container, *signal).await?;
        }
        let (exchange, archives) = Exchange::new(self, &spec.project.namespace, &current, &files).await?;
        let editing = async move {
            exchange.stage(archives).await?;
            exchange.edit(reloading.as_ref(), [&earlier, &later]).await
        };
        self.finishing(Box::pin(editing)).await
    }

    async fn require_signal_handler(&self, namespace: &Namespace, container: &str, signal: Signal) -> Result<(), DockerError> {
        let read = async |file: String| self.run_within(namespace, container, &["cat", &file], &[""; 0], Limits { .. }).await;
        let status = async |process: &str| {
            let malformed = |source| DockerError::malformed(format!("signals of process {process} in container `{container}`"), source);
            Status::from_buf_read(read(format!("/proc/{process}/status")).await?.as_slice()).map_err(malformed)
        };
        let first = status("1").await?;
        let is_waiting = match read("/proc/1/wchan".to_owned()).await {
            Err(DockerError::Exited { .. }) => false,
            place => place?.starts_with(b"do_sigtimedwait"),
        };
        let program = if is_waiting || passes_signals_on(&first) {
            let children = read("/proc/1/task/1/children".to_owned()).await?;
            OptionFuture::from(String::from_utf8_lossy(&children).split_whitespace().next().map(status)).await.transpose()?
        } else {
            Some(first)
        };
        let is_heard = program.is_none_or(|program| (program.sigblk | program.sigcgt) & bit(signal) != 0);
        is_heard.ok_or_else(|| DockerError::IgnoredSignal { container: container.to_owned(), signal })
    }

    async fn reload(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> {
        match &spec.reload {
            Reload::Signal(signal) => self.signal(&spec.project.namespace, container, *signal).await,
            Reload::Command(words) => self.output(container, ExecConfig { cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() }).await.map(drop),
        }?;
        self.wait_ready(spec, container).await
    }

    pub(crate) async fn contents(&self, namespace: &Namespace, container: &ContainerSummary) -> Result<Contents, DockerError> {
        let Some(created) = namespace.value(container.labels.as_ref(), Label::Contents) else { return Ok(Contents::default()) };
        let read = |text: &[u8]| decode::<Contents>("digests of the files of a container", text);
        let created = read(created.as_bytes()).unwrap_or_default();
        let recorded = self.read_archived(summary_id(container)?, &Contents::path(namespace), Limits { .. }).await?;
        let unknown = |created: &Contents| Contents(created.0.keys().map(|path| (path.clone(), None)).collect());
        Ok(recorded.map_or_else(|| created.clone(), |recorded| read(&recorded).unwrap_or_else(|_| unknown(&created))))
    }
}

const fn bit(signal: Signal) -> u64 { 1 << (signal as u32 - 1) }

fn passes_signals_on(process: &Status) -> bool {
    [Signal::Hup, Signal::Int, Signal::Quit, Signal::Usr1, Signal::Usr2, Signal::Term].map(bit).into_iter().all(|signal| process.sigblk & signal != 0 && process.sigcgt & signal == 0)
}

fn former(spec: &ContainerSpec, earlier: &Contents, uploads: &[Upload]) -> ContainerSpec {
    let revision = spec.revision.as_ref().zip(earlier.revision()).map(|(current, digest)| current.at(digest.clone()));
    let restored =
        |upload: &Upload| uploads.iter().find(|former| former.path == absolute(&upload.path)).map_or_else(|| upload.clone(), |former| Upload { bytes: former.bytes.clone(), ..upload.clone() });
    ContainerSpec { uploads: spec.uploads.iter().map(restored).collect(), revision, ..spec.clone() }
}
