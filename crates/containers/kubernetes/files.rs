use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{
    Affinity, Container, EnvVar, EnvVarSource, NodeAffinity, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm, ObjectFieldSelector, PersistentVolumeClaim, Pod, PodSecurityContext, PodSpec,
    PodTemplateSpec, Secret,
};
use kube::ResourceExt;
use kube::api::{AttachParams, AttachedProcess, ObjectMeta, PostParams};
use nonempty_collections::{NEVec, nev};
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};
use tokio_util::io::StreamReader;
use tokio_util::task::AbortOnDropHandle;
use zirbana_service_manager::supervision::Stop;

use crate::claims::{AccessMode, Claim, names};
use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::obstacles::is_ended;
use crate::program::{Mount, Program, User, Workload};
use crate::tasks::{Outcome, Progress, Task, gated};

// --- [VALUES] --------------------------------------------------------------------------

const CLAIM: &str = concat!(env!("CARGO_PKG_NAME"), "/claim");

const OPENING: &str = concat!(env!("CARGO_PKG_NAME"), "/opening-until");

const ROOT: &str = "/claim";

const LOST_AND_FOUND: &str = "lost+found";

const PAUSE: Duration = Duration::from_secs(1);

const BEAT: Duration = Duration::from_secs(10);

const SILENCE: Duration = Duration::from_mins(2);

// --- [SCRIPTS]

const HOLD: &str = r#"
    trap 'kill -s KILL -- -1 2>/dev/null; rm -rf --one-file-system -- "$1/.incomplete"' EXIT
    trap 'exit' TERM
    while [ "$(timeout "$2" head -c 1)" = . ]; do :; done"#;

const OWN: &str = r#"
    [ "$0" = "$HOLDER" ] || { echo 'another caller has the claim open' >&2; exit 129; }"#;

const LIST: &str = r#"
    set -e
    cd -- "$1"
    for folder in */; do [ ! -d "$folder" ] || printf '%s\0' "${folder%/}"; done"#;

const PROBE: &str = r#"
    [ -z "$(ls -A -- "$1/$2" 2>/dev/null)" ] || printf occupied"#;

const ARCHIVE: &str = r#"
    folder=$1
    shift
    exec tar --create --file=- --directory="$folder" --numeric-owner --acls --xattrs --sparse --anchored "$@" ."#;

const CLEAR: &str = r#"
    set -e
    cd -- "$1"
    while kill -s KILL "$(cat /tmp/filling 2>/dev/null)" 2>/dev/null; do sleep 0.1; done
    rm -rf --one-file-system -- .incomplete /tmp/filling"#;

const FILL: &str = "
    mkdir -- .incomplete
    chmod g-s -- .incomplete
    echo $$ >/tmp/filling
    exec tar --extract --file=- --directory=.incomplete --numeric-owner --same-owner --same-permissions --acls --xattrs --xattrs-include='*' --warning=no-timestamp --new-volume-script=false";

const SETTLE: &str = r#"
    set -e
    cd -- "$1"
    echo $$ >/tmp/filling
    sync --file-system -- .incomplete
    mv -T -- .incomplete "$2"
    sync -- .
    rm -f /tmp/filling"#;

const REMOVE: &str = r#"
    [ ! -e "$2" ] || mv -T -- "$2" .incomplete
    exec rm -rf --one-file-system -- .incomplete"#;

const KEEP_TAKEN: &str = r#"
    for stage in taken settling restored; do [ ! -d "$2.$stage" ] || { printf taken; exit; }; done"#;

const EXCHANGE: &str = r#"
    [ ! -d "$2" ] || mv -T -- "$2" "$2.taken"
    if [ -d "$2.taken" ]; then
        for entry in * .[!.]* ..?*; do
            case $entry in "$2.taken" | lost+found) ;; *) rm -rf --one-file-system -- "$entry" ;; esac
        done
        rm -rf --one-file-system -- "$2.taken/lost+found"
        sync --file-system -- .
        mv -T -- "$2.taken" "$2.settling"
    fi
    if [ -d "$2.settling" ]; then
        for entry in "$2.settling"/* "$2.settling"/.[!.]* "$2.settling"/..?*; do
            if [ -e "$entry" ] || [ -L "$entry" ]; then mv -t . -- "$entry"; fi
        done
        sync --file-system -- .
        mv -T -- "$2.settling" "$2.restored"
    fi
    sync -- .
    [ -d "$2.restored" ] || { echo 'nothing was staged to replace the files of this claim' >&2; exit 1; }"#;

const MEASURE: &str = r#"
    exec df --block-size=1 --output=size,avail -- "$1""#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub struct Folder(String);

impl Folder {
    pub fn new(name: impl Into<String>) -> Result<Self, KubernetesError> {
        let name = name.into();
        let is_reserved = name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) || name == LOST_AND_FOUND;
        if is_reserved { Err(KubernetesError::Folder { name }) } else { Ok(Self(name)) }
    }

    fn staged(&self) -> Self { Self(format!(".incomplete-{self}")) }

    fn is_reached_by(&self, pod: &Pod, claim: &str) -> bool {
        let volumes = pod.spec.iter().flat_map(|spec| spec.volumes.iter().flatten());
        let volumes = volumes.filter(|volume| volume.persistent_volume_claim.as_ref().is_some_and(|source| source.claim_name == claim)).map(|volume| volume.name.as_str()).collect::<BTreeSet<_>>();
        let containers = pod.spec.iter().flat_map(|spec| spec.containers.iter().chain(spec.init_containers.iter().flatten()));
        let mut mounts = containers.flat_map(|container| container.volume_mounts.iter().flatten());
        mounts.any(|mount| volumes.contains(mount.name.as_str()) && mount.sub_path.as_deref().is_none_or(|path| Path::new(path).starts_with(&self.0)))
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
    pub async fn open_claim(&self, claim: &Claim, uid: &str, tools: &Program, deadline: Instant) -> Result<OpenClaim, KubernetesError> {
        let (name, pod) = (&claim.name, pod_name(&claim.name));
        self.identified(name, uid).await?.ok_or_else(|| KubernetesError::Absent { object: ObjectName::of::<PersistentVolumeClaim>(name) })?;
        let (created, secrets) = loop {
            self.release(name, deadline).await?;
            match self.create_holder(claim, tools, deadline).await {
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
            match task.reach(deadline, |progress| matches!(progress, Progress::Running { .. } | Progress::Ended(_))).await? {
                Progress::Ended(outcome) => return Err(KubernetesError::Refused { object: ObjectName::of::<Pod>(&pod), reason: outcome.to_string() }),
                Progress::Prepared | Progress::Pending(_) | Progress::Running { .. } | Progress::Ending { .. } => (),
            }
            let attached = self.objects::<Pod>().attach(&pod, &AttachParams { stdin: true, stdout: false, stderr: false, ..AttachParams::default() }).await?;
            Ok((task, AbortOnDropHandle::new(tokio::spawn(hold(attached)))))
        };
        match opening.await {
            Ok((holder, lease)) => Ok(OpenClaim { namespace: self.clone(), claim: name.clone(), holder, lease, changing: Mutex::default() }),
            Err(failure) => {
                let removed = self.delete::<Pod>(&pod, &created.uid().unwrap_or_default()).await;
                removed.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), pod, "could not remove the pod of a claim that was not opened"));
                Err(failure)
            }
        }
    }

    async fn create_holder(&self, claim: &Claim, tools: &Program, deadline: Instant) -> Result<(Pod, Vec<Secret>), KubernetesError> {
        let Claim { name, access, .. } = claim;
        let users = self.mounting(name, |pod| !is_ended(pod) && !is_holder(pod, name)).await?;
        let host = match access {
            AccessMode::ReadWriteOncePod => NEVec::try_from_vec(names(&users)).map_or(Ok(None), |pods| Err(KubernetesError::InUse { claim: name.clone(), pods }))?,
            AccessMode::ReadWriteOnce => users.iter().filter_map(|pod| pod.spec.as_ref()).find(|spec| spec.node_name.is_some()),
            AccessMode::ReadWriteMany | AccessMode::ReadOnlyMany => None,
        };
        let pod = pod_name(name);
        let Workload { template, secrets, .. } = holder(claim, tools).workload(&pod, &self.owner.labels());
        let until = self.cluster.server_time(Timestamp::now()).saturating_add(deadline.saturating_duration_since(Instant::now())).unwrap_or(Timestamp::MAX);
        let annotations = BTreeMap::from([(CLAIM.to_owned(), name.clone()), (OPENING.to_owned(), until.to_string())]);
        let own = tools.user.map(|user| user.group.unwrap_or(user.id).into());
        let group = own.or_else(|| users.iter().find_map(|pod| pod.spec.as_ref()?.security_context.as_ref()?.fs_group));
        let creation = PostParams { dry_run: false, field_manager: Some(self.owner.field_manager()) };
        let created = self.objects::<Pod>().create(&creation, &gated(&pod, attachable(template, annotations, (host, group)), None)).await?;
        Ok((created, secrets))
    }

    pub(crate) async fn release(&self, claim: &str, deadline: Instant) -> Result<(), KubernetesError> {
        let pod = self.objects::<Pod>().get_opt(&pod_name(claim)).await?;
        let Some(pod) = pod.filter(|pod| self.owner.owns(Some(pod.labels())) && is_holder(pod, claim)) else { return Ok(()) };
        let opening = pod.annotations().get(OPENING).and_then(|until| until.parse::<Timestamp>().ok());
        let left = opening.and_then(|until| Duration::try_from(until.duration_since(self.cluster.server_time(Timestamp::now()))).ok()).unwrap_or_default();
        let earlier = self.task((&pod).into());
        match earlier.reach(deadline.min(Instant::now() + left), |progress| !matches!(progress, Progress::Prepared | Progress::Pending(_))).await {
            Err(KubernetesError::Pending { .. }) if Instant::now() < deadline => earlier.withdraw().await?,
            Err(KubernetesError::Pending { .. }) => (),
            opened => drop(opened?),
        }
        self.finish(claim, &earlier, deadline).await
    }

    async fn finish(&self, claim: &str, holder: &Task, deadline: Instant) -> Result<(), KubernetesError> {
        let pod = &holder.attempt().name;
        match holder.reach(deadline, |progress| matches!(progress, Progress::Ended(_))).await {
            Err(KubernetesError::Pending { .. }) => return Err(KubernetesError::InUse { claim: claim.to_owned(), pods: nev![pod.clone()] }),
            Ok(Progress::Ended(Outcome::Missing)) => return Ok(()),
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

    fn pod(&self) -> &str { &self.holder.attempt().name }
}

async fn hold(mut attached: AttachedProcess) {
    let Some(mut input) = attached.stdin() else { return };
    while input.write_all(b".").await.is_ok() {
        sleep(BEAT).await;
    }
}

fn pod_name(claim: &str) -> String { format!("{claim}-files") }

fn is_holder(pod: &Pod, claim: &str) -> bool { pod.annotations().get(CLAIM).is_some_and(|held| held == claim) }

fn holder(claim: &Claim, tools: &Program) -> Program {
    let words = [HOLD, "sh", ROOT, &SILENCE.as_secs().to_string()].map(str::to_owned);
    let mount = Mount { claim: claim.name.clone(), read_only: claim.access == AccessMode::ReadOnlyMany, .. };
    Program {
        command: Some(nev!["sh".to_owned(), "-c".to_owned()]),
        arguments: words.into(),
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

fn attachable(PodTemplateSpec { metadata, spec }: PodTemplateSpec, annotations: BTreeMap<String, String>, (host, group): (Option<&PodSpec>, Option<i64>)) -> PodTemplateSpec {
    let (metadata, spec) = (metadata.unwrap_or_default(), spec.unwrap_or_default());
    let annotations = metadata.annotations.into_iter().flatten().chain(annotations).collect();
    let uid = EnvVarSource { field_ref: Some(ObjectFieldSelector { api_version: None, field_path: "metadata.uid".to_owned() }), ..EnvVarSource::default() };
    let holder = EnvVar { name: "HOLDER".to_owned(), value: None, value_from: Some(uid) };
    let containers = spec.containers.into_iter().map(|container| Container { env: Some(vec![holder.clone()]), stdin: Some(true), stdin_once: Some(true), ..container }).collect();
    let fs_group_change_policy = group.map(|_| "OnRootMismatch".to_owned());
    let security_context = spec.security_context.map(|context| PodSecurityContext { fs_group: group, fs_group_change_policy, ..context });
    let affinity = match host.and_then(|host| host.node_name.clone()) {
        Some(node) => Some(pinned(spec.affinity, node)),
        None => spec.affinity,
    };
    let tolerations = host.and_then(|host| host.tolerations.clone());
    PodTemplateSpec { metadata: Some(ObjectMeta { annotations: Some(annotations), ..metadata }), spec: Some(PodSpec { affinity, containers, security_context, tolerations, ..spec }) }
}

fn pinned(affinity: Option<Affinity>, node: String) -> Affinity {
    let affinity = affinity.unwrap_or_default();
    let nodes = affinity.node_affinity.unwrap_or_default();
    let terms = nodes.required_during_scheduling_ignored_during_execution.map_or_else(|| vec![NodeSelectorTerm::default()], |selector| selector.node_selector_terms);
    let requirement = NodeSelectorRequirement { key: "metadata.name".to_owned(), operator: "In".to_owned(), values: Some(vec![node]) };
    let node_selector_terms = terms.into_iter().map(|term| NodeSelectorTerm { match_fields: Some(vec![requirement.clone()]), ..term }).collect();
    let nodes = NodeAffinity { required_during_scheduling_ignored_during_execution: Some(NodeSelector { node_selector_terms }), ..nodes };
    Affinity { node_affinity: Some(nodes), ..affinity }
}

// --- [FOLDERS]

impl OpenClaim {
    pub async fn folders(&self) -> Result<BTreeSet<Folder>, KubernetesError> {
        let listed = self.run(&[LIST], &[]).await?;
        Ok(String::from_utf8_lossy(&listed).split_terminator('\0').filter_map(|name| Folder::new(name).ok()).collect())
    }

    pub async fn read(&self, folder: Option<&Folder>) -> Result<impl AsyncRead + Send + Unpin + use<>, KubernetesError> {
        let words = match folder {
            Some(folder) => vec![format!("{ROOT}/{folder}")],
            None => vec![ROOT.to_owned(), "--exclude=./.incomplete*".to_owned(), format!("--exclude=./{LOST_AND_FOUND}")],
        };
        let output = self.namespace.stream_output(self.pod(), &self.shell(&[ARCHIVE], words)).await?;
        Ok(StreamReader::new(output.map_err(|failure| io::Error::new(failure.kind(), failure)).boxed()))
    }

    pub async fn write(&self, folder: &Folder, archive: impl AsyncRead + Send) -> Result<String, KubernetesError> {
        let _changing = self.changing.lock().await;
        let occupied = self.run(&[PROBE], &[folder]).await?;
        occupied.is_empty().ok_or_else(|| KubernetesError::Exists { object: ObjectName { kind: "Folder".to_owned(), name: folder.to_string() }, reason: "it has contents".to_owned() })?;
        self.fill(folder, archive).await
    }

    async fn fill(&self, folder: &Folder, archive: impl AsyncRead + Send) -> Result<String, KubernetesError> {
        let filling = async {
            let remarks = self.namespace.feed(self.pod(), &self.shell(&[CLEAR, FILL], [ROOT.to_owned()]), archive).await?;
            self.run(&[SETTLE], &[folder]).await.map(|_| remarks)
        };
        match filling.await {
            Err(failure) => {
                let cleared = self.run(&[CLEAR], &[]).await;
                cleared.map_or_else(|error| tracing::debug!(error = %Report::new(error), pod = self.pod(), "could not remove a folder that was filled halfway"), drop);
                Err(failure)
            }
            filled => filled,
        }
    }

    pub async fn remove(&self, folder: &Folder) -> Result<(), KubernetesError> {
        let _changing = self.changing.lock().await;
        let (Self { namespace, claim, .. }, own) = (self, self.pod());
        let users = namespace.mounting(claim, |pod| !is_ended(pod) && pod.name_any() != own && folder.is_reached_by(pod, claim)).await?;
        NEVec::try_from_vec(names(&users)).map_or(Ok(()), |pods| Err(KubernetesError::InUse { claim: claim.clone(), pods }))?;
        self.run(&[CLEAR, REMOVE], &[folder]).await.map(drop)
    }

    pub async fn room(&self) -> Result<Room, KubernetesError> {
        let measured = self.run(&[MEASURE], &[]).await?;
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
        if !self.run(&[PROBE], &[&staged]).await?.is_empty() {
            return Ok(());
        }
        let Room { free, .. } = self.room().await?;
        (needed <= free).ok_or_else(|| KubernetesError::Room { claim: self.claim.clone(), needed, free })?;
        self.fill(&staged, archive).await.map(drop)
    }

    pub async fn exchange(&self, name: &Folder, deadline: Instant) -> Result<(), KubernetesError> {
        let _changing = self.changing.lock().await;
        let (Self { namespace, claim, .. }, own) = (self, self.pod());
        while let Some(pods) = NEVec::try_from_vec(names(&namespace.mounting(claim, |pod| !is_ended(pod) && pod.name_any() != own).await?)) {
            (Instant::now() < deadline).ok_or_else(|| KubernetesError::InUse { claim: claim.clone(), pods })?;
            sleep(PAUSE).await;
        }
        self.run(&[CLEAR, EXCHANGE], &[&name.staged()]).await.map(drop)
    }

    pub async fn discard(&self, name: &Folder) -> Result<bool, KubernetesError> {
        let _changing = self.changing.lock().await;
        Ok(self.run(&[CLEAR, KEEP_TAKEN, REMOVE], &[&name.staged()]).await?.is_empty())
    }

    async fn run(&self, script: &[&str], folders: &[&Folder]) -> Result<Vec<u8>, KubernetesError> {
        let words = iter::once(ROOT.to_owned()).chain(folders.iter().map(ToString::to_string));
        self.namespace.stream_output(self.pod(), &self.shell(script, words)).await?.map_ok(Vec::<u8>::from).try_concat().await
    }

    fn shell(&self, script: &[&str], words: impl IntoIterator<Item = String>) -> Vec<String> {
        let script = iter::once(OWN).chain(script.iter().copied()).collect::<String>();
        ["sh", "-c", &script, &self.holder.attempt().uid].map(str::to_owned).into_iter().chain(words).collect()
    }
}
