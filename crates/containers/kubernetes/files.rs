use core::{pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::ErrorKind;
use std::path::Path;

use jiff::Timestamp;
use k8s_openapi::api::core::v1::{
    Affinity, Container, EnvVar, EnvVarSource, NodeSelectorRequirement, NodeSelectorTerm, ObjectFieldSelector, PersistentVolumeClaim, Pod, PodSecurityContext, PodSpec, Secret,
};
use kube::ResourceExt;
use kube::api::{AttachParams, AttachedProcess, ObjectMeta, PostParams};
use nonempty_collections::{NEVec, nev};
use tokio::io::{AsyncRead, AsyncWriteExt, copy, sink};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};
use tokio_util::task::AbortOnDropHandle;
use zirbana_service_manager::supervision::Stop;

use crate::claims::{AccessMode, names};
use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::delete;
use crate::program::{Mount, Program, User, Workload, required};
use crate::tasks::{Progress, Task, gated};

// --- [VALUES] --------------------------------------------------------------------------

const CLAIM: &str = concat!(env!("CARGO_PKG_NAME"), "/claim");

const OPENING: &str = concat!(env!("CARGO_PKG_NAME"), "/opening-until");

const ROOT: &str = "/claim";

const LOST_AND_FOUND: &str = "lost+found";

const PAUSE: Duration = Duration::from_secs(1);

const BEAT: Duration = Duration::from_secs(10);

const SILENCE: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Folder(String);

impl Folder {
    pub fn new(name: impl Into<String>) -> Result<Self, KubernetesError> {
        let name = name.into();
        let is_reserved = name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) || name == LOST_AND_FOUND;
        if is_reserved { Err(KubernetesError::Refused { object: Self(name).object(), reason: "it needs one visible name in its claim, and no path".to_owned() }) } else { Ok(Self(name)) }
    }

    fn object(&self) -> ObjectName { ObjectName { kind: "Folder".to_owned(), name: self.to_string() } }

    fn staged(&self) -> Self { Self(format!(".incomplete-{self}")) }

    fn is_reached_by(&self, pod: &Pod, claim: &str) -> bool {
        let volumes = pod.spec.iter().flat_map(|spec| spec.volumes.iter().flatten());
        let volumes = volumes.filter(|volume| volume.persistent_volume_claim.as_ref().is_some_and(|source| source.claim_name == claim)).map(|volume| volume.name.as_str()).collect::<BTreeSet<_>>();
        let containers = pod.spec.iter().flat_map(|spec| spec.containers.iter().chain(spec.init_containers.iter().flatten()));
        let mut mounts = containers.flat_map(|container| container.volume_mounts.iter().flatten());
        mounts.any(|mount| volumes.contains(mount.name.as_str()) && mount.sub_path.as_deref().is_none_or(|path| Path::new(path).starts_with(&self.0)))
    }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
enum Step {
    Hold,
    List,
    Probe,
    Measure,
    Archive,
    Clear,
    Fill,
    Settle,
    Remove,
    Discard,
    Exchange,
}

impl Step {
    fn command(self, holder: &str, words: impl IntoIterator<Item = String>) -> impl Iterator<Item = String> {
        ["sh", "-c", include_str!("files.sh"), holder, &self.to_string(), ROOT].map(str::to_owned).into_iter().chain(words)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    pub bytes: u64,
    pub free: u64,
}

#[derive(Debug)]
pub struct OpenClaim {
    namespace: Namespace,
    claim: String,
    holder: Task,
    lease: AbortOnDropHandle<()>,
    changing: Mutex<()>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LEASE]

impl Namespace {
    pub async fn open_claim(&self, name: &str, uid: &str, tools: &Program, deadline: Instant) -> Result<OpenClaim, KubernetesError> {
        let claim = self.identified(name, uid).await?.ok_or_else(|| KubernetesError::Absent { object: ObjectName::of::<PersistentVolumeClaim>(name) })?;
        let (access, pod) = (AccessMode::widest(&claim), pod_name(name));
        let (created, secrets) = loop {
            self.release(name, deadline).await?;
            match self.create_holder(name, access, tools, deadline).await {
                Err(failure) if failure.kind() == ErrorKind::AlreadyExists && Instant::now() < deadline => {
                    let rival = self.owned::<Pod>(&pod).await?;
                    rival.is_none_or(|rival| is_holder(&rival, name)).then_some(()).ok_or(failure)?;
                    sleep(PAUSE).await;
                }
                created => break created?,
            }
        };
        let opening = async {
            let task = self.supply(&created, secrets).await?;
            task.start(deadline, None).await?;
            let progress = task.reach(deadline, |progress| !matches!(progress, Progress::Prepared | Progress::Pending(_) | Progress::Ending { .. })).await?;
            matches!(progress, Progress::Running { .. }).ok_or_else(|| KubernetesError::Refused { object: ObjectName::of::<Pod>(&pod), reason: progress.to_string() })?;
            let attached = self.objects::<Pod>().attach(&pod, &AttachParams { stdin: true, stdout: false, stderr: false, ..AttachParams::default() }).await?;
            Ok((task, AbortOnDropHandle::new(tokio::spawn(hold(attached)))))
        };
        match opening.await {
            Ok((holder, lease)) => Ok(OpenClaim { namespace: self.clone(), claim: name.to_owned(), holder, lease, changing: Mutex::default() }),
            Err(failure) => {
                let removed = delete(&self.objects::<Pod>(), &pod, &created.uid().unwrap_or_default()).await;
                removed.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), pod, "could not remove the pod of a claim that was not opened"));
                Err(failure)
            }
        }
    }

    async fn create_holder(&self, name: &str, access: AccessMode, tools: &Program, deadline: Instant) -> Result<(Pod, Vec<Secret>), KubernetesError> {
        let users = self.mounting(name, |pod| !pod.is_ended && !is_holder(pod.object, name)).await?;
        let host = match access {
            AccessMode::ReadWriteOncePod => NEVec::try_from_vec(names(&users)).map_or(Ok(None), |pods| Err(KubernetesError::InUse { claim: name.to_owned(), pods }))?,
            AccessMode::ReadWriteOnce => users.iter().filter_map(|pod| pod.spec.as_ref()).find(|spec| spec.node_name.is_some()),
            AccessMode::ReadWriteMany | AccessMode::ReadOnlyMany => None,
        };
        let own = tools.user.map(|user| user.group.unwrap_or(user.id).into());
        let group = own.or_else(|| users.iter().find_map(|pod| pod.spec.as_ref()?.security_context.as_ref()?.fs_group));

        let Workload { name: pod, template, secrets, .. } = holder(name, access, tools).workload(&pod_name(name), &self.owner.labels());
        let until = self.cluster.server_time(Timestamp::now()).saturating_add(deadline.saturating_duration_since(Instant::now())).unwrap_or(Timestamp::MAX);
        let annotations = BTreeMap::from([(CLAIM.to_owned(), name.to_owned()), (OPENING.to_owned(), until.to_string())]);
        let Pod { metadata, spec, .. } = gated(&pod, template, None);
        let spec = spec.unwrap_or_default();
        let uid = EnvVarSource { field_ref: Some(ObjectFieldSelector { api_version: None, field_path: "metadata.uid".to_owned() }), ..EnvVarSource::default() };
        let holder = EnvVar { name: "HOLDER".to_owned(), value: None, value_from: Some(uid) };
        let attachable = |container: Container| Container { env: Some(vec![holder.clone()]), stdin: Some(true), stdin_once: Some(true), ..container };
        let fs_group_change_policy = group.map(|_| "OnRootMismatch".to_owned());
        let declared = Pod {
            metadata: ObjectMeta { annotations: Some(annotations), ..metadata },
            spec: Some(PodSpec {
                affinity: host.and_then(|host| host.node_name.clone()).map(on_node).or(spec.affinity),
                containers: spec.containers.into_iter().map(attachable).collect(),
                security_context: spec.security_context.map(|context| PodSecurityContext { fs_group: group, fs_group_change_policy, ..context }),
                tolerations: host.and_then(|host| host.tolerations.clone()),
                ..spec
            }),
            status: None,
        };
        let creation = PostParams { dry_run: false, field_manager: Some(self.owner.field_manager()) };
        let created = match self.objects::<Pod>().create(&creation, &declared).await.map_err(KubernetesError::from) {
            Err(failure) if failure.kind() == ErrorKind::AlreadyExists => {
                let known = self.owned::<Pod>(&pod).await?;
                known.filter(|known| known.annotations().get(OPENING) == declared.annotations().get(OPENING)).ok_or(failure)?
            }
            created => created?,
        };
        Ok((created, secrets))
    }

    pub(crate) async fn release(&self, claim: &str, deadline: Instant) -> Result<(), KubernetesError> {
        let pod = self.objects::<Pod>().get_opt(&pod_name(claim)).await?;
        let Some(pod) = pod.filter(|pod| self.owner.owns(Some(pod.labels())) && is_holder(pod, claim)) else { return Ok(()) };
        let opening = pod.annotations().get(OPENING).and_then(|until| until.parse::<Timestamp>().ok());
        let left = opening.and_then(|until| Duration::try_from(until.duration_since(self.cluster.server_time(Timestamp::now()))).ok()).unwrap_or_default();
        let earlier = self.task((&pod).into());
        match earlier.reach(deadline.min(Instant::now() + left), |progress| !progress.is_waiting()).await {
            Err(KubernetesError::Pending { .. }) if Instant::now() < deadline => earlier.withdraw().await?,
            Err(KubernetesError::Pending { .. }) => (),
            opened => drop(opened?),
        }
        self.finish(claim, &earlier, deadline).await
    }

    async fn finish(&self, claim: &str, holder: &Task, deadline: Instant) -> Result<(), KubernetesError> {
        let pod = &holder.attempt.name;
        match holder.reach(deadline, |progress| matches!(progress, Progress::Ended(_))).await {
            Err(KubernetesError::Pending { .. }) => return Err(KubernetesError::InUse { claim: claim.to_owned(), pods: nev![pod.clone()] }),
            ended => drop(ended?),
        }
        holder.stop().await?;
        self.vacated(pod, deadline, |_: &Pod| "its node has not let go of it yet".to_owned()).await
    }
}

impl OpenClaim {
    pub async fn close(self, deadline: Instant) -> Result<(), KubernetesError> {
        let Self { namespace, claim, holder, lease, .. } = self;
        drop(lease);
        namespace.finish(&claim, &holder, deadline).await
    }

    fn pod(&self) -> &str { &self.holder.attempt.name }

    fn uid(&self) -> &str { &self.holder.attempt.uid }
}

async fn hold(mut attached: AttachedProcess) {
    let Some(mut input) = attached.stdin() else { return };
    while input.write_all(b".").await.is_ok() {
        sleep(BEAT).await;
    }
}

fn pod_name(claim: &str) -> String { format!("{claim}-files") }

fn is_holder(pod: &Pod, claim: &str) -> bool { pod.annotations().get(CLAIM).is_some_and(|held| held == claim) }

fn holder(claim: &str, access: AccessMode, tools: &Program) -> Program {
    let mount = Mount { claim: claim.to_owned(), read_only: access == AccessMode::ReadOnlyMany, .. };
    Program {
        command: NEVec::try_from_vec(Step::Hold.command("sh", [SILENCE.as_secs().to_string()]).collect()),
        arguments: Vec::new(),
        listener: None,
        readiness: None,
        ready_within: None,
        liveness: None,
        stop: Stop { signal: None, within: Duration::from_mins(1) },
        user: Some(User { id: 0, group: Some(0) }),
        gpus: None,
        mounts: BTreeMap::from([(ROOT.to_owned(), mount)]),
        ..tools.clone()
    }
}

fn on_node(node: String) -> Affinity {
    let requirement = NodeSelectorRequirement { key: "metadata.name".to_owned(), operator: "In".to_owned(), values: Some(vec![node]) };
    required(NodeSelectorTerm { match_expressions: None, match_fields: Some(vec![requirement]) })
}

// --- [FOLDERS]

impl OpenClaim {
    pub async fn folders(&self) -> Result<BTreeSet<Folder>, KubernetesError> {
        let listed = self.run(Step::List, None).await?;
        Ok(String::from_utf8_lossy(&listed).split_terminator('\0').filter_map(|name| Folder::new(name).ok()).collect())
    }

    pub async fn read(&self, folder: Option<&Folder>) -> Result<impl AsyncRead + Send + Unpin + use<>, KubernetesError> {
        let words = match folder {
            Some(folder) => vec![folder.to_string()],
            None => vec![".".to_owned(), "--exclude=./.incomplete*".to_owned(), format!("--exclude=./{LOST_AND_FOUND}")],
        };
        self.namespace.commands(self.pod()).open(Step::Archive.command(self.uid(), words)).await
    }

    pub async fn write(&self, folder: &Folder, archive: impl AsyncRead + Send) -> Result<String, KubernetesError> {
        let _changing = self.changing.lock().await;
        let occupied = self.run(Step::Probe, Some(folder)).await?;
        occupied.is_empty().ok_or_else(|| KubernetesError::Exists { object: folder.object(), reason: "it has contents".to_owned() })?;
        self.fill(folder, archive).await
    }

    async fn fill(&self, folder: &Folder, archive: impl AsyncRead + Send) -> Result<String, KubernetesError> {
        let filling = async {
            let mut archive = pin!(archive);
            let filled = self.namespace.commands(self.pod()).open(Step::Fill.command(self.uid(), [])).await?.output(&mut archive).await?;
            let remarks = String::from_utf8_lossy(&filled.stderr).trim_end().to_owned();
            filled.success("tar").map_err(|source| KubernetesError::Failed { pod: self.pod().to_owned(), source })?;
            copy(&mut archive, &mut sink()).await?;
            self.run(Step::Settle, Some(folder)).await.map(|_| remarks)
        };
        match filling.await {
            Err(failure) => {
                let cleared = self.run(Step::Clear, None).await;
                cleared.map_or_else(|error| tracing::debug!(error = %Report::new(error), pod = self.pod(), "could not remove a folder that was filled halfway"), drop);
                Err(failure)
            }
            filled => filled,
        }
    }

    pub async fn remove(&self, folder: &Folder) -> Result<(), KubernetesError> {
        let _changing = self.changing.lock().await;
        let (Self { namespace, claim, .. }, own) = (self, self.pod());
        namespace.require_unused(claim, |pod| !pod.is_ended && pod.object.name_any() != own && folder.is_reached_by(pod.object, claim)).await?;
        self.run(Step::Remove, Some(folder)).await.map(drop)
    }

    pub async fn room(&self) -> Result<Room, KubernetesError> {
        let measured = self.run(Step::Measure, None).await?;
        let measured = String::from_utf8_lossy(&measured);
        let numbers = measured.lines().nth(1).into_iter().flat_map(str::split_ascii_whitespace).filter_map(|number| number.parse::<u64>().ok()).collect::<Vec<_>>();
        match numbers[..] {
            [bytes, free] => Ok(Room { bytes, free }),
            _ => Err(KubernetesError::Refused { object: ObjectName::of::<PersistentVolumeClaim>(&self.claim), reason: format!("its size and free room read `{}`", measured.trim()) }),
        }
    }

    // --- [CONTENTS]

    pub async fn stage(&self, name: &Folder, needed: u64, archive: impl AsyncRead + Send) -> Result<(), KubernetesError> {
        let _changing = self.changing.lock().await;
        let staged = name.staged();
        if !self.run(Step::Probe, Some(&staged)).await?.is_empty() {
            return Ok(());
        }
        let Room { free, .. } = self.room().await?;
        (needed <= free).ok_or_else(|| KubernetesError::Room { claim: self.claim.clone(), needed, free })?;
        self.fill(&staged, archive).await.map(drop)
    }

    pub async fn exchange(&self, name: &Folder, deadline: Instant) -> Result<(), KubernetesError> {
        let _changing = self.changing.lock().await;
        let (Self { namespace, claim, .. }, own) = (self, self.pod());
        let require_unused = || namespace.require_unused(claim, |pod| !pod.is_ended && pod.object.name_any() != own);
        while let Err(failure) = require_unused().await {
            (matches!(failure, KubernetesError::InUse { .. }) && Instant::now() < deadline).ok_or(failure)?;
            sleep(PAUSE).await;
        }
        self.run(Step::Exchange, Some(&name.staged())).await.map(drop)
    }

    pub async fn discard(&self, name: &Folder) -> Result<bool, KubernetesError> {
        let _changing = self.changing.lock().await;
        Ok(self.run(Step::Discard, Some(&name.staged())).await?.is_empty())
    }

    async fn run(&self, step: Step, folder: Option<&Folder>) -> Result<Vec<u8>, KubernetesError> {
        self.namespace.commands(self.pod()).within(Duration::MAX).exec(step.command(self.uid(), folder.map(ToString::to_string))).await
    }
}
