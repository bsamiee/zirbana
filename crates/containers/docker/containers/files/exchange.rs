use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::ContainerSummary;
use futures::future::{FutureExt, join_all};
use itertools::Itertools;
use oci_spec::image::Digest;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use zirbana_registry::sha256;
use zirbana_service_manager::supervision::{Reload, Signal};

use super::{FileOwner, FileUpdate, Upload, UploadChange, absolute};
use crate::client::ProjectClient;
use crate::containers::specification::ContainerSpec;
use crate::containers::{Revision, State, comparison::Difference, summary_id};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Namespace};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, derive_more::From)]
#[serde(transparent)]
pub struct Contents(BTreeMap<String, Option<Digest>>);

impl Contents {
    const ARCHIVE: &'static str = "/";

    pub fn revision(&self) -> Option<&Digest> { self.0.get(Self::ARCHIVE)?.as_ref() }

    pub(crate) fn declared(spec: &ContainerSpec) -> Self {
        let archive = spec.revision.iter().map(|revision| (Self::ARCHIVE.to_owned(), revision.digest.clone()));
        let files = spec.uploads.iter().map(|upload| (upload.path.clone(), sha256(upload.bytes.expose_secret())));
        Self(archive.chain(files).map(|(path, digest)| (path, Some(digest))).collect())
    }

    pub(crate) fn update(&self, spec: &ContainerSpec) -> Result<Option<Edit>, Difference> {
        let revised = match (&spec.revision, self.0.get(Self::ARCHIVE)) {
            (None, None) => Ok(None),
            (Some(Revision { digest, .. }), Some(Some(current))) if digest == current => Ok(None),
            (Some(Revision { update: Some((earlier, files)), .. }), Some(Some(current))) if earlier == current && !files.nests() => Ok(Some(files.clone())),
            (Some(_), _) | (None, Some(_)) => Err(Difference::Files),
        }?;
        let declared = Self::declared(spec).0;
        let changed = spec
            .uploads
            .iter()
            .filter(|upload| matches!(upload.on_change, UploadChange::Reload | UploadChange::Replace) && self.0.get(&upload.path) != declared.get(&upload.path))
            .cloned()
            .collect::<Vec<_>>();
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
    client: ProjectClient,
    container: String,
    files: FileUpdate,
}

impl Exchange {
    fn unfenced(&self) -> Self { Self { client: self.client.unfenced(), ..self.clone() } }
    fn paths(&self) -> Vec<String> { self.files.removed.iter().chain(self.files.uploads.iter().map(|upload| &upload.path)).map(|path| absolute(path)).collect() }

    fn beside(&self, path: &str, version: &str) -> String {
        let (folder, file) = path.rsplit_once('/').unwrap_or_default();
        format!("{folder}/.{}.{file}.{version}", self.client.project.namespace)
    }

    async fn run(&self, step: Step) -> Result<(), DockerError> {
        let FileUpdate { removed, replaces_folders, .. } = &self.files;
        let (mark, removals, replaces_folders) = (format!(".{}", self.client.project.namespace), removed.len().to_string(), replaces_folders.to_string());
        let command = ["sh", "-c", include_str!("exchange.sh"), "sh", step.into(), &mark, &removals, &replaces_folders];
        self.client.run_within(&self.container, &command, &self.paths()).boxed().await.map(drop)
    }

    async fn stage(&self) -> Result<(), DockerError> {
        let next = self.files.uploads.iter().map(|upload| (self.beside(&absolute(&upload.path), "next"), upload));
        match self.client.upload_at(&self.container, next).await {
            staged @ (Ok(()) | Err(DockerError::Fenced(_))) => staged,
            failed => DockerError::cleaned(failed, self.unfenced().run(Step::Restore).await),
        }
    }

    async fn record(&self, contents: &Contents) -> Result<(), DockerError> {
        let record = Upload { path: Contents::path(&self.client.project.namespace), owner: FileOwner::Ids(0, 0), bytes: serde_json::to_vec(contents)?.into(), .. };
        self.client.upload(&self.container, &[record]).await
    }

    async fn undo(&self, spec: &ContainerSpec, earlier: &Contents, failure: DockerError) -> EditError {
        let undoing = async {
            self.run(Step::Restore).await?;
            self.client.reload(spec, &self.container).await?;
            self.record(earlier).await
        };
        let Err(refused) = undoing.await else { return EditError::Undone(failure) };
        tracing::debug!(container = self.container, error = %Report::new(refused), "a program does not go on with its former files, so a new container starts with them");
        match self.former(spec, earlier).await {
            Ok(former) => EditError::Stranded { failure, former: Box::new(former) },
            Err(cleanup) => EditError::Undone(DockerError::Cleanup { failure: Box::new(failure), cleanup: Box::new(cleanup) }),
        }
    }

    async fn former(&self, spec: &ContainerSpec, earlier: &Contents) -> Result<ContainerSpec, DockerError> {
        let (current, changed) = (self.client.container(&self.container).await?, self.paths());
        current.is_some_and(|current| current.state != State::Paused).ok_or_else(|| DockerError::missing(&self.container))?;
        let restoring = spec.uploads.iter().map(async |upload| {
            let path = absolute(&upload.path);
            if !changed.contains(&path) {
                return Ok(upload.clone());
            }
            let former = match self.client.read_archived(&self.container, &self.beside(&path, "former")).await? {
                None => self.client.read_archived(&self.container, &path).await?,
                former => former,
            };
            Ok(former.map_or_else(|| upload.clone(), |bytes| Upload { bytes: bytes.into(), ..upload.clone() }))
        });
        let uploads = join_all(restoring).await.into_iter().collect::<Result<_, DockerError>>()?;
        let revision = spec.revision.as_ref().zip(earlier.revision()).map(|(current, digest)| current.at(digest.clone()));
        Ok(ContainerSpec { uploads, revision, ..spec.clone() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub async fn update_files(&self, container: &str, files: FileUpdate) -> Result<(), DockerError> {
        let current = self.container(container).await?.ok_or_else(|| DockerError::missing(container))?;
        if !current.is_running() {
            files.removed.is_empty().ok_or_else(|| DockerError::missing(format!("running program of container {container}")))?;
            return self.upload(&current.id, &files.uploads).await;
        }
        let exchange = Exchange { client: self.clone(), container: current.id, files };
        let updating = async move {
            exchange.stage().await?;
            exchange.run(Step::Replace).await
        };
        self.finishing(Box::pin(updating)).await
    }

    pub(crate) async fn edit(&self, spec: &ContainerSpec, container: &str, Edit { files, earlier, later }: Edit) -> Result<(), EditError> {
        let reloading = files.uploads.iter().any(|upload| upload.on_change == UploadChange::Reload).then(|| spec.clone());
        if let Some(ContainerSpec { reload: Reload::Signal(signal), .. }) = &reloading {
            self.require_signal_handler(container, *signal).await?;
        }
        let exchange = Exchange { client: self.clone(), container: container.to_owned(), files };
        let editing = async move {
            exchange.stage().await?;
            exchange.record(&earlier.agreeing(&later)).await?;
            exchange.run(Step::Change).await?;
            if let Some(spec) = &reloading
                && let Err(failure) = exchange.client.reload(spec, &exchange.container).await
            {
                return Err(match failure {
                    DockerError::Fenced(_) => EditError::from(failure),
                    failure => exchange.unfenced().undo(spec, &earlier, failure).await,
                });
            }
            exchange.run(Step::Forget).await?;
            Ok(exchange.record(&later).await?)
        };
        self.finishing(Box::pin(editing)).await
    }

    pub(crate) async fn contents(&self, container: &ContainerSummary) -> Result<Contents, DockerError> {
        let namespace = &self.project.namespace;
        let Some(created) = namespace.value(container.labels.as_ref(), Label::Contents) else { return Ok(Contents::default()) };
        let read = |text: &[u8]| decode::<Contents>("digests of the files of a container", text);
        let created = read(created.as_bytes()).unwrap_or_default();
        let recorded = self.read_archived(summary_id(container)?, &Contents::path(namespace)).await?;
        Ok(match recorded {
            None => created,
            Some(recorded) => read(&recorded).unwrap_or_else(|_| created.agreeing(&Contents::default())),
        })
    }

    async fn require_signal_handler(&self, container: &str, signal: Signal) -> Result<(), DockerError> {
        const STATUS: &str = "cat /proc/1/wchan; echo; for child in $(cat /proc/1/task/1/children); do cat /proc/$child/status; break; done; cat /proc/1/status";
        let printed = self.run_within(container, &["sh", "-c", STATUS], &[""; 0]).await?;
        let printed = String::from_utf8_lossy(&printed);
        let masks = printed.lines().filter_map(|line| u64::from_str_radix(line.strip_prefix("SigBlk:").or_else(|| line.strip_prefix("SigCgt:"))?.trim(), 16).ok());
        let program = match masks.tuples::<(_, _)>().collect::<Vec<_>>()[..] {
            [.., first] if !(printed.starts_with("do_sigtimedwait") || passes_signals_on(first)) => Some(first),
            [child, _] => Some(child),
            _ => None,
        };
        let is_heard = program.is_none_or(|(blocked, caught)| (blocked | caught) & bit(signal) != 0);
        is_heard.ok_or_else(|| DockerError::IgnoredSignal { container: container.to_owned(), signal })
    }

    async fn reload(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> {
        match &spec.reload {
            Reload::Signal(signal) => self.signal(container, *signal).await,
            Reload::Command(words) => self.commands(container).exec(words).await.map(drop),
        }?;
        self.wait_ready(&self.present(container, &spec.name).await?).await
    }
}

const fn bit(signal: Signal) -> u64 { 1 << (signal as u32 - 1) }

fn passes_signals_on((blocked, caught): (u64, u64)) -> bool {
    [Signal::Hup, Signal::Int, Signal::Quit, Signal::Usr1, Signal::Usr2, Signal::Term].map(bit).into_iter().all(|signal| blocked & signal != 0 && caught & signal == 0)
}
