use core::fmt::Display;
use core::ops::Sub;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::FutureExt;
use futures::future::{BoxFuture, join, join_all, join3, join4};
use itertools::{Either, Itertools};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::authorization::v1::{ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec};
use k8s_openapi::api::core::v1::{self, Container, Node, PersistentVolumeClaim, Pod, PodSpec};
use k8s_openapi::api::storage::v1::StorageClass;
use kube::ResourceExt;
use kube::api::{ListParams, ObjectMeta, PostParams};
use serde_json::{Value, json};

use crate::claims::{AccessMode, Claim, Storage};
use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::program::{Program, Workload, claims, takes_gpus};
use crate::quotas::{Amount, Room, amounts, requests};
use crate::versions::Version;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Finding {
    #[display("{_0}")]
    Refused(KubernetesError),
    #[display("{_0} does not exist")]
    Absent(ObjectName),
    #[display("in all, {_0}")]
    Limited(Room),
    #[display("{copies} copies share {nodes} nodes, as {}", claim.as_ref().map_or_else(|| "no others are large enough".to_owned(), |claim| format!("one node at a time can mount claim `{claim}`")))]
    Crowded { copies: u16, nodes: usize, claim: Option<String> },
    #[display("root alone can read `{_0}`, and nothing says which user the image runs as")]
    Unreadable(String),
    #[display("`{field}` is {} here and {} in the cluster", words(declared.as_ref()), words(admitted.as_ref()))]
    Changed { field: String, declared: Option<Value>, admitted: Option<Value> },
    #[display("nobody knows before the start: {_0}")]
    Unknown(KubernetesError),
}

fn words(value: Option<&Value>) -> &dyn Display { value.map_or(&"not stated" as &dyn Display, |value| value) }

impl Finding {
    pub const fn prevents_start(&self) -> bool {
        match self {
            Self::Refused(_) | Self::Absent(_) | Self::Limited(_) => true,
            Self::Crowded { .. } | Self::Unreadable(_) | Self::Changed { .. } | Self::Unknown(_) => false,
        }
    }

    pub(crate) async fn all(rehearsals: impl IntoIterator<Item = BoxFuture<'_, Vec<KubernetesError>>>) -> Result<Vec<Self>, KubernetesError> {
        join_all(rehearsals).await.into_iter().flatten().map(Self::of).collect()
    }

    fn judge<T>(answer: Result<T, KubernetesError>, conclude: impl FnOnce(T) -> Result<Vec<Self>, KubernetesError>) -> Result<Vec<Self>, KubernetesError> {
        match answer {
            Ok(answer) => conclude(answer),
            Err(failure) => failure.denied().map(|failure| vec![Self::Unknown(failure)]),
        }
    }

    pub(crate) fn of(failure: KubernetesError) -> Result<Self, KubernetesError> {
        match (failure.status().map(|status| status.code), failure.kind(), failure) {
            (_, _, KubernetesError::Absent { object }) => Ok(Self::Absent(object)),
            (Some(400), _, failure) => Ok(Self::Unknown(failure)),
            (_, ErrorKind::AlreadyExists | ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied, failure) => Ok(Self::Refused(failure)),
            (.., failure) => Err(failure),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADMISSION]

impl Version {
    pub async fn propose(&self, workload: &Workload, copies: u16) -> Result<Vec<Finding>, KubernetesError> {
        let declared = workload.template.spec.clone().unwrap_or_default();
        let (admission, pod) = match self.admitted(workload).await {
            Ok(admitted) => (changes(&declared, &admitted), admitted),
            Err(failure) if failure.kind() == ErrorKind::PermissionDenied && !self.is_admissible(&declared).await? => (vec![Finding::Unknown(failure)], declared),
            Err(failure) => (vec![Finding::of(failure)?], declared),
        };
        let (lifecycle, quotas, modes, nodes) =
            join4(self.rehearse(workload.clone(), copies), self.namespace.quotas(&pod, |limit, _| limit), self.modes(&pod), self.namespace.objects::<Node>().list(&ListParams::default())).await;
        let quotas = Finding::judge(quotas, |quotas| Ok(quotas.into_iter().filter(|room| room.copies < usize::from(copies)).map(Finding::Limited).collect()));
        let access = Finding::judge(modes, |modes| Ok(modes.into_iter().filter_map(|(claim, mode)| access(claim, mode, copies)).collect()));
        let nodes = Finding::judge(nodes.map_err(KubernetesError::from), |nodes| Ok(crowded(&nodes.items, &pod, copies)?.into_iter().collect()));
        let findings = [admission, lifecycle?, access?, quotas?, nodes?].into_iter().flatten().chain(unreadable(&pod));
        let (mut absent, others): (BTreeSet<_>, Vec<_>) = findings.partition_map(|finding| match finding {
            Finding::Absent(object) => Either::Left(object),
            finding => Either::Right(finding),
        });
        let absent = match absent.take(&ObjectName::of::<v1::Namespace>(&self.namespace.name)) {
            Some(namespace) => BTreeSet::from([namespace]),
            None => absent,
        };
        Ok(absent.into_iter().map(Finding::Absent).chain(others).collect())
    }

    async fn admitted(&self, workload: &Workload) -> Result<PodSpec, KubernetesError> {
        let template = workload.template.clone();
        let metadata = ObjectMeta { generate_name: Some(format!("{}-", self.name)), ..template.metadata.unwrap_or_default() };
        let pod = Pod { metadata, spec: template.spec, status: None };
        let admitted = self.namespace.objects::<Pod>().create(&PostParams { dry_run: true, field_manager: None }, &pod).await?;
        Ok(admitted.spec.unwrap_or_default())
    }

    async fn is_admissible(&self, pod: &PodSpec) -> Result<bool, KubernetesError> {
        let creation = ResourceAttributes { namespace: Some(self.namespace.name.clone()), resource: Some("pods".to_owned()), verb: Some("create".to_owned()), ..ResourceAttributes::default() };
        let spec = SelfSubjectAccessReviewSpec { non_resource_attributes: None, resource_attributes: Some(creation) };
        let review = self.namespace.objects::<SelfSubjectAccessReview>().create(&PostParams::default(), &SelfSubjectAccessReview { spec, ..SelfSubjectAccessReview::default() }).await?;
        let is_allowed = review.status.is_some_and(|status| status.allowed);
        let is_full = readable(self.namespace.quotas(pod, Sub::sub).await)?.iter().any(|room| room.copies == 0);
        Ok(is_allowed && !is_full)
    }

    async fn rehearse(&self, Workload { template, secrets, listener, min_ready, .. }: Workload, copies: u16) -> Result<Vec<Finding>, KubernetesError> {
        let namespace = &self.namespace;
        let (selection, strategy) = (ListParams::default().labels(&self.selector()), self.strategy(&template).await?);
        let lifecycle = [
            namespace.rehearse(self.deployment(template, copies, min_ready, strategy)).boxed(),
            namespace.rehearse(self.disruption_budget()).boxed(),
            namespace.rehearse_watch::<Deployment>(&selection).boxed(),
            namespace.rehearse_watch::<Pod>(&selection).boxed(),
            namespace.rehearse_end::<Deployment>(&self.name).boxed(),
        ];
        let secrets = secrets.into_iter().map(|secret| namespace.rehearse(secret).boxed());
        let service = listener.map(|listener| namespace.rehearse(self.service(listener)).boxed());
        Finding::all(lifecycle.into_iter().chain(secrets).chain(service)).await
    }
}

impl Namespace {
    pub async fn propose_claim(&self, claim: &Claim) -> Result<Vec<Finding>, KubernetesError> {
        let volume = self.volume(claim).map(|volume| self.rehearse(volume).boxed());
        let (findings, classless) = join(Finding::all(volume.into_iter().chain([self.rehearse(self.request(claim)).boxed()])), self.classless(claim)).await;
        Ok(findings?.into_iter().chain(classless?).collect())
    }

    async fn classless(&self, claim: &Claim) -> Result<Vec<Finding>, KubernetesError> {
        const DEFAULT: &str = "storageclass.kubernetes.io/is-default-class";
        let Storage::Provisioned { class: None, .. } = claim.storage else { return Ok(Vec::new()) };
        let is_default = |class: &StorageClass| class.annotations().get(DEFAULT).is_some_and(|stated| stated == "true");
        let listed = self.objects::<StorageClass>().list(&ListParams::default()).await.map_err(KubernetesError::from);
        let reason = "it names no storage class, and the cluster has none by default".to_owned();
        let refusal = Finding::Refused(KubernetesError::Refused { object: ObjectName::of::<PersistentVolumeClaim>(&claim.name), reason });
        Finding::judge(listed, |classes| Ok((!classes.iter().any(is_default)).then_some(refusal).into_iter().collect()))
    }
}

fn readable<T: Default>(answer: Result<T, KubernetesError>) -> Result<T, KubernetesError> { answer.or_else(|failure| failure.denied().map(|_| T::default())) }

// --- [COMPARISON]

fn changes(declared: &PodSpec, admitted: &PodSpec) -> Vec<Finding> {
    let names = |pod: &PodSpec| json!(pod.containers.iter().chain(pod.init_containers.iter().flatten()).map(|container| &container.name).collect::<BTreeSet<_>>());
    let limits = |pod: &PodSpec| program(pod).and_then(|program| program.resources.as_ref()?.limits.clone()).unwrap_or_default();
    let ([known, all], stated) = ([declared, admitted].map(names), limits(declared));
    let containers = (known != all).then(|| Finding::Changed { field: "containers".to_owned(), declared: Some(known), admitted: Some(all) });
    let limited = limits(admitted).into_iter().filter(|(resource, _)| !stated.contains_key(resource));
    let limited = limited.map(|(resource, amount)| Finding::Changed { field: format!("limits.{resource}"), declared: None, admitted: Some(json!(amount)) });
    differences("spec", &json!(declared), Some(&json!(admitted))).into_iter().chain(limited).chain(containers).collect()
}

fn program(pod: &PodSpec) -> Option<&Container> { pod.containers.iter().find(|container| container.name == Program::CONTAINER) }

fn differences(field: &str, declared: &Value, admitted: Option<&Value>) -> Vec<Finding> {
    match (declared, admitted) {
        (Value::Object(fields), Some(Value::Object(others))) => fields.iter().flat_map(|(name, value)| differences(&format!("{field}.{name}"), value, others.get(name))).collect(),
        (Value::Array(items), others) if items.iter().all(Value::is_object) => {
            let others = others.and_then(Value::as_array).map_or_default(Vec::as_slice);
            let nearest = items.iter().enumerate().map(|(index, item)| {
                let field = format!("{field}[{index}]");
                others.iter().map(|other| differences(&field, item, Some(other))).min_by_key(Vec::len).unwrap_or_else(|| differences(&field, item, None))
            });
            nearest.flatten().collect()
        }
        (declared, Some(admitted)) if is_same(declared, admitted) => Vec::new(),
        (declared, admitted) => vec![Finding::Changed { field: field.to_owned(), declared: Some(declared.clone()), admitted: admitted.cloned() }],
    }
}

fn is_same(declared: &Value, admitted: &Value) -> bool {
    let amount = |value: &Value| value.as_str().and_then(|text| text.parse::<Amount>().ok());
    declared == admitted || amount(declared).is_some_and(|declared| amount(admitted) == Some(declared))
}

fn unreadable(pod: &PodSpec) -> impl Iterator<Item = Finding> {
    const OTHERS: i32 = 0o004;
    let has_group = pod.security_context.as_ref().is_some_and(|context| context.fs_group.is_some());
    let files = pod.volumes.iter().flatten().filter(move |volume| !has_group && volume.name == Program::FILES).filter_map(|volume| volume.secret.as_ref()?.items.as_ref());
    let private = files.flatten().filter(|file| file.mode.is_some_and(|mode| mode & OTHERS == 0));
    let mounts = program(pod).and_then(|program| program.volume_mounts.as_deref()).unwrap_or_default();
    private.filter_map(move |file| mounts.iter().find(|mount| mount.name == Program::FILES && mount.sub_path.as_ref() == Some(&file.path))).map(|mount| Finding::Unreadable(mount.mount_path.clone()))
}

// --- [CAPACITY]

impl Version {
    pub async fn room(&self, workload: &Workload) -> Result<Option<Room>, KubernetesError> {
        let pod = match self.admitted(workload).await {
            Err(failure) if failure.is_transient() => return Err(failure),
            admitted => admitted.unwrap_or_else(|_| workload.template.spec.clone().unwrap_or_default()),
        };
        let versions = format!("{}={}", Self::PROGRAM, self.program);
        let (versions, quotas, modes) = join3(self.namespace.list::<Deployment>(&versions), self.namespace.quotas(&pod, Sub::sub), self.modes(&pod)).await;
        let (own, others) = versions?.into_iter().partition::<Vec<_>, _>(|version| version.name_any() == self.name);
        let own = own.iter().filter_map(|version| usize::try_from(version.status.as_ref()?.replicas?).ok()).sum::<usize>();
        let others = others.iter().filter(|version| occupies(version)).filter_map(|version| Some((version, version.spec.template.spec.as_ref()?))).collect::<Vec<_>>();
        let quotas = readable(quotas)?.into_iter().map(|room| Room { copies: room.copies.saturating_add(own), ..room });
        let modes = readable(modes)?.into_iter().filter_map(|(claim, mode)| Room::of_claim(&claim, mode?, others.iter().any(|(_, pod)| claims(pod).contains(&claim.as_str()))));
        let taken = others.iter().find(|(_, other)| takes_gpus(&pod) && takes_gpus(other));
        let gpus = taken.map(|(version, _)| Room { copies: 0, object: ObjectName::of::<Deployment>(version.name_any()), reason: "has GPUs".to_owned() });
        Ok(quotas.chain(modes).chain(gpus).min_by_key(|room| room.copies))
    }

    pub(crate) async fn modes(&self, pod: &PodSpec) -> Result<BTreeMap<String, Option<AccessMode>>, KubernetesError> {
        let read = claims(pod).unique().map(async |name| {
            let claim = self.namespace.objects::<PersistentVolumeClaim>().get_opt(name).await?;
            Ok::<_, KubernetesError>((name.to_owned(), claim.as_ref().map(AccessMode::widest)))
        });
        join_all(read).await.into_iter().collect()
    }
}

impl Room {
    fn of_claim(claim: &str, mode: AccessMode, is_taken: bool) -> Option<Self> {
        let copies = match mode {
            AccessMode::ReadWriteOncePod => usize::from(!is_taken),
            AccessMode::ReadWriteOnce if is_taken => 0,
            AccessMode::ReadWriteOnce | AccessMode::ReadWriteMany | AccessMode::ReadOnlyMany => return None,
        };
        Some(Self { copies, object: ObjectName::of::<PersistentVolumeClaim>(claim), reason: format!("is {mode}") })
    }
}

fn crowded(nodes: &[Node], pod: &PodSpec, copies: u16) -> Result<Option<Finding>, KubernetesError> {
    let needed = requests(pod)?;
    let sizes = nodes.iter().map(|node| amounts(node.status.as_ref().and_then(|status| status.allocatable.as_ref()))).collect::<Result<Vec<_>, _>>()?;
    let suitable = sizes.iter().filter(|size| needed.iter().all(|(resource, needed)| size.get(resource).is_some_and(|amount| amount >= needed))).count();
    Ok((suitable < usize::from(copies)).then_some(Finding::Crowded { copies, nodes: suitable, claim: None }))
}

fn access(claim: String, mode: Option<AccessMode>, copies: u16) -> Option<Finding> {
    let Some(mode) = mode else { return Some(Finding::Absent(ObjectName::of::<PersistentVolumeClaim>(claim))) };
    let alone = Room::of_claim(&claim, mode, false).map(|room| (room.copies < usize::from(copies)).then_some(Finding::Limited(room)));
    alone.unwrap_or_else(|| (copies > 1 && !mode.is_shared()).then_some(Finding::Crowded { copies, nodes: 1, claim: Some(claim) }))
}

fn occupies(version: &Deployment) -> bool {
    let status = version.status.as_ref();
    let counts = [version.spec.replicas.or(Some(1)), status.and_then(|status| status.replicas), status.and_then(|status| status.terminating_replicas)];
    counts.into_iter().flatten().any(|copies| copies > 0)
}
