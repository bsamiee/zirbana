use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::FutureExt;
use futures::future::{OptionFuture, join_all, join3, join4};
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
use crate::quotas::{Allowance, Amount, amounts, requests};
use crate::versions::Version;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Finding {
    #[display("{_0}")]
    Refused(KubernetesError),
    #[display("{_0} does not exist")]
    Absent(ObjectName),
    #[display("claim `{claim}` is {mode}, so {}", if *mode == AccessMode::ReadWriteOncePod { "one copy alone can start" } else { "copies on a second node cannot start" })]
    Access { claim: String, mode: AccessMode },
    #[display("root alone can read `{_0}`, and nothing says which user the image runs as")]
    Unreadable(String),
    #[display("the cluster drops `{field}`, declared as {value}")]
    Dropped { field: String, value: Value },
    #[display("the cluster makes `{field}` {to} in place of {from}")]
    Changed { field: String, from: Value, to: Value },
    #[display("the cluster limits each copy to {amount} of {resource}")]
    Limited { resource: String, amount: Amount },
    #[display("the cluster adds container `{_0}`")]
    Sidecar(String),
    #[display("quota `{}` allows {} of {} in all, too little for {copies} copies of {}", allowance.quota, allowance.limit, allowance.resource, allowance.needed)]
    Quota { allowance: Allowance, copies: u16 },
    #[display("{suitable} nodes are large enough for a copy, too few for {copies} copies on nodes of their own")]
    Nodes { suitable: usize, copies: u16 },
    #[display("nobody knows before the start: {_0}")]
    Unknown(KubernetesError),
}

impl Finding {
    #[must_use]
    pub const fn prevents_start(&self) -> bool {
        match self {
            Self::Refused(_) | Self::Absent(_) | Self::Access { mode: AccessMode::ReadWriteOncePod, .. } | Self::Quota { .. } => true,
            Self::Access { .. } | Self::Unreadable(_) | Self::Dropped { .. } | Self::Changed { .. } | Self::Limited { .. } | Self::Sidecar(_) | Self::Nodes { .. } | Self::Unknown(_) => false,
        }
    }

    pub(crate) fn of(failure: KubernetesError) -> Result<Self, KubernetesError> {
        match (failure.status().map(|status| status.code), failure.kind(), failure) {
            (_, _, KubernetesError::Absent { object }) => Ok(Self::Absent(object)),
            (Some(400), _, failure) => Ok(Self::Unknown(failure)),
            (_, ErrorKind::AlreadyExists | ErrorKind::InvalidInput | ErrorKind::PermissionDenied, failure) => Ok(Self::Refused(failure)),
            (.., failure) => Err(failure),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{copies} copies fit, as {limit}")]
pub struct Room {
    pub copies: usize,
    pub limit: Limit,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Limit {
    #[display("{_0}")]
    Quota(Allowance),
    #[display("claim `{claim}` is {mode}")]
    Claim { claim: String, mode: AccessMode },
    #[display("another version has GPUs")]
    Gpus,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADMISSION]

impl Version {
    pub async fn propose(&self, workload: &Workload, copies: u16) -> Result<Vec<Finding>, KubernetesError> {
        let declared = workload.template.spec.clone().unwrap_or_default();
        let (pod, admission) = match self.admitted(workload).await {
            Ok(admitted) => changes(&declared, &admitted).map(|changes| (admitted, changes))?,
            Err(failure) if failure.kind() == ErrorKind::PermissionDenied && !self.is_admissible(&declared).await? => (declared, vec![Finding::Unknown(failure)]),
            Err(failure) => (declared, vec![Finding::of(failure)?]),
        };
        let (lifecycle, allowances, claims, nodes) = join4(self.rehearse(workload.clone(), copies), self.namespace.allowances(&pod), self.access(&pod, copies), self.suitable(&pod, copies)).await;
        let quotas = match unanswered(allowances)? {
            Ok(allowances) =>
                allowances.into_iter().filter(|allowance| allowance.limit.divided_by(allowance.needed) < usize::from(copies)).map(|allowance| Finding::Quota { allowance, copies }).collect(),
            Err(unknown) => vec![unknown],
        };
        let findings = [admission, lifecycle?, claims?].into_iter().flatten().chain(quotas).chain(nodes?).chain(unreadable(&pod));
        let (mut absent, others): (BTreeSet<_>, Vec<_>) = findings.partition_map(|finding| match finding {
            Finding::Absent(object) => Either::Left(object),
            finding => Either::Right(finding),
        });
        let absent = match absent.take(&ObjectName::of::<v1::Namespace>(self.namespace.name())) {
            Some(namespace) => BTreeSet::from([namespace]),
            None => absent,
        };
        Ok(absent.into_iter().map(Finding::Absent).chain(others).collect())
    }

    async fn admitted(&self, workload: &Workload) -> Result<PodSpec, KubernetesError> {
        let template = workload.template.clone();
        let metadata = ObjectMeta { generate_name: Some(format!("{}-", self.name())), ..template.metadata.unwrap_or_default() };
        let pod = Pod { metadata, spec: template.spec, status: None };
        let admitted = self.namespace.objects::<Pod>().create(&PostParams { dry_run: true, field_manager: None }, &pod).await?;
        Ok(admitted.spec.unwrap_or_default())
    }

    async fn is_admissible(&self, pod: &PodSpec) -> Result<bool, KubernetesError> {
        let creation = ResourceAttributes { namespace: Some(self.namespace.name().to_owned()), resource: Some("pods".to_owned()), verb: Some("create".to_owned()), ..ResourceAttributes::default() };
        let spec = SelfSubjectAccessReviewSpec { non_resource_attributes: None, resource_attributes: Some(creation) };
        let review = self.namespace.objects::<SelfSubjectAccessReview>().create(&PostParams::default(), &SelfSubjectAccessReview { spec, ..SelfSubjectAccessReview::default() }).await?;
        let is_allowed = review.status.is_some_and(|status| status.allowed);
        let is_full = unanswered(self.namespace.allowances(pod).await)?.is_ok_and(|allowances| allowances.iter().any(|allowance| allowance.copies() == 0));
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
            namespace.rehearse_end::<Deployment>(self.name()).boxed(),
        ];
        let secrets = secrets.into_iter().map(|secret| namespace.rehearse(secret).boxed());
        let service = listener.map(|listener| namespace.rehearse(self.service(listener)).boxed());
        let answers = join_all(lifecycle.into_iter().chain(secrets).chain(service)).await;
        answers.into_iter().flatten().map(Finding::of).collect()
    }
}

impl Namespace {
    pub async fn propose_claim(&self, claim: &Claim) -> Result<Vec<Finding>, KubernetesError> {
        let volume = OptionFuture::from(self.volume(claim).map(|volume| self.rehearse(volume)));
        let (volume, request, classless) = join3(volume, self.rehearse(self.request(claim)), self.classless(claim)).await;
        volume.into_iter().flatten().chain(request).map(Finding::of).chain(classless.transpose()).collect()
    }

    async fn classless(&self, claim: &Claim) -> Result<Option<Finding>, KubernetesError> {
        const DEFAULT: &str = "storageclass.kubernetes.io/is-default-class";
        let Storage::Provisioned { class: None, .. } = claim.storage else { return Ok(None) };
        let is_default = |class: &StorageClass| class.annotations().get(DEFAULT).is_some_and(|stated| stated == "true");
        let listed = self.objects::<StorageClass>().list(&ListParams::default()).await.map_err(KubernetesError::from);
        Ok(match unanswered(listed)? {
            Ok(classes) if classes.iter().any(is_default) => None,
            Ok(_) => {
                let reason = "it names no storage class, and the cluster has none by default".to_owned();
                Some(Finding::Refused(KubernetesError::Refused { object: ObjectName::of::<PersistentVolumeClaim>(&claim.name), reason }))
            }
            Err(unknown) => Some(unknown),
        })
    }
}

fn unanswered<T>(answer: Result<T, KubernetesError>) -> Result<Result<T, Finding>, KubernetesError> {
    match answer {
        Err(failure) if failure.kind() == ErrorKind::PermissionDenied => Ok(Err(Finding::Unknown(failure))),
        answer => answer.map(Ok),
    }
}

// --- [COMPARISON]

fn changes(declared: &PodSpec, admitted: &PodSpec) -> Result<Vec<Finding>, KubernetesError> {
    let names = |pod: &PodSpec| pod.containers.iter().chain(pod.init_containers.iter().flatten()).map(|container| container.name.clone()).collect::<BTreeSet<_>>();
    let sidecars = &names(admitted) - &names(declared);
    let (known, limits) = (limits(declared)?, limits(admitted)?);
    let limited = limits.into_iter().filter(|(resource, _)| !known.contains_key(resource)).map(|(resource, amount)| Finding::Limited { resource, amount });
    Ok(differences("spec", &json!(declared), Some(&json!(admitted))).into_iter().chain(limited).chain(sidecars.into_iter().map(Finding::Sidecar)).collect())
}

fn limits(pod: &PodSpec) -> Result<BTreeMap<String, Amount>, KubernetesError> { amounts(program(pod).and_then(|program| program.resources.as_ref()?.limits.as_ref())) }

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
        (from, Some(to)) => vec![Finding::Changed { field: field.to_owned(), from: from.clone(), to: to.clone() }],
        (value, None) => vec![Finding::Dropped { field: field.to_owned(), value: value.clone() }],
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
        let versions = format!("{}={}", Self::PROGRAM, self.program());
        let (versions, allowances, modes) = join3(self.namespace.list::<Deployment>(&versions), self.namespace.allowances(&pod), self.modes(&pod)).await;
        let (own, others) = versions?.into_iter().partition::<Vec<_>, _>(|version| version.name_any() == self.name());
        let own = own.iter().filter_map(|version| usize::try_from(version.status.as_ref()?.replicas?).ok()).sum::<usize>();
        let others = others.iter().filter(|version| occupies(version)).filter_map(|version| version.spec.template.spec.as_ref()).collect::<Vec<_>>();
        let quotas = unanswered(allowances)?.unwrap_or_default().into_iter().map(|allowance| Room { copies: allowance.copies().saturating_add(own), limit: Limit::Quota(allowance) });
        let modes = unanswered(modes)?.unwrap_or_default().into_iter().filter_map(|(claim, mode)| {
            let mode = mode?;
            let is_taken = others.iter().any(|pod| claims(pod).contains(&claim.as_str()));
            let copies = match mode {
                AccessMode::ReadWriteOncePod | AccessMode::ReadWriteOnce if is_taken => 0,
                AccessMode::ReadWriteOncePod => 1,
                AccessMode::ReadWriteOnce | AccessMode::ReadWriteMany | AccessMode::ReadOnlyMany => return None,
            };
            Some(Room { copies, limit: Limit::Claim { claim, mode } })
        });
        let gpus = (takes_gpus(&pod) && others.iter().any(|pod| takes_gpus(pod))).then_some(Room { copies: 0, limit: Limit::Gpus });
        Ok(quotas.chain(modes).chain(gpus).min_by_key(|room| room.copies))
    }

    async fn suitable(&self, pod: &PodSpec, copies: u16) -> Result<Option<Finding>, KubernetesError> {
        let nodes = match unanswered(self.namespace.objects::<Node>().list(&ListParams::default()).await.map_err(KubernetesError::from))? {
            Ok(nodes) => nodes.items,
            Err(unknown) => return Ok(Some(unknown)),
        };
        let needed = requests(pod)?;
        let sizes = nodes.iter().map(|node| amounts(node.status.as_ref().and_then(|status| status.allocatable.as_ref()))).collect::<Result<Vec<_>, _>>()?;
        let suitable = sizes.iter().filter(|size| needed.iter().all(|(resource, needed)| size.get(resource).is_some_and(|amount| amount >= needed))).count();
        Ok((suitable < usize::from(copies)).then_some(Finding::Nodes { suitable, copies }))
    }

    async fn access(&self, pod: &PodSpec, copies: u16) -> Result<Vec<Finding>, KubernetesError> {
        let modes = match unanswered(self.modes(pod).await)? {
            Ok(modes) => modes,
            Err(unknown) => return Ok(vec![unknown]),
        };
        let findings = modes.into_iter().filter_map(|(claim, mode)| match mode {
            None => Some(Finding::Absent(ObjectName::of::<PersistentVolumeClaim>(claim))),
            Some(mode @ (AccessMode::ReadWriteOncePod | AccessMode::ReadWriteOnce)) if copies > 1 => Some(Finding::Access { claim, mode }),
            Some(AccessMode::ReadWriteOncePod | AccessMode::ReadWriteOnce | AccessMode::ReadWriteMany | AccessMode::ReadOnlyMany) => None,
        });
        Ok(findings.collect())
    }

    pub(crate) async fn modes(&self, pod: &PodSpec) -> Result<BTreeMap<String, Option<AccessMode>>, KubernetesError> {
        let read = claims(pod).unique().map(async |name| {
            let claim = self.namespace.objects::<PersistentVolumeClaim>().get_opt(name).await?;
            let modes = claim.map(|claim| claim.spec.and_then(|spec| spec.access_modes).unwrap_or_default());
            let widest = modes.map(|modes| modes.iter().filter_map(|mode| mode.parse().ok()).max().unwrap_or(AccessMode::ReadWriteOnce));
            Ok::<_, KubernetesError>((name.to_owned(), widest))
        });
        join_all(read).await.into_iter().collect()
    }
}

fn occupies(version: &Deployment) -> bool {
    let status = version.status.as_ref();
    let counts = [version.spec.replicas.or(Some(1)), status.and_then(|status| status.replicas), status.and_then(|status| status.terminating_replicas)];
    counts.into_iter().flatten().any(|copies| copies > 0)
}
