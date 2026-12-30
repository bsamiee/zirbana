use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde::Serialize;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, ProcessReference};
use zirbana::route::Addressed;
use zirbana_docker::Docker;
use zirbana_docker::containers::supervision::Dispatch;
use zirbana_kubernetes::Namespace;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_reachability::paths::Path;
use zirbana_reverse_proxy::traefik::Protocol;
use zirbana_telemetry::ServiceIdentity;

use super::configuration::{Configuration, Origin};
use super::container::{self, DockerRuntime, listening};
use super::image::Runnable;
use super::pods::{self, PodRuntime};
use crate::DeploymentError;
use crate::host::boxed;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::Backend;
use crate::observation::instrumentation;
use crate::state::release::{ReleaseVersion, Replica};
use crate::state::replicas::Member;
use crate::state::work::workloads::{Exit, Generation};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

#[derive(Clone, Copy)]
pub(crate) struct Version<'run> {
    pub app: &'run App,
    pub name: &'run Name,
    pub process: &'run Process,
    pub image: &'run Runnable,
    pub configuration: &'run Configuration,
    pub published: Option<NonZero<u16>>,
    pub routes: &'run [&'run Addressed],
}

impl Version<'_> {
    pub(super) const SITE_FILE: &str = "/public/zirbana.json";

    pub(crate) fn reference(&self) -> ProcessReference { ProcessReference { app: self.app.id.clone(), process: self.name.clone() } }

    pub(crate) const fn release(&self) -> Option<Uuid> {
        match self.configuration.origin {
            Origin::Release(id) => Some(id),
            Origin::Checkout | Origin::Session { .. } => None,
        }
    }

    // --- [VARIABLES]

    pub(super) fn identity(&self, release: Option<Uuid>) -> impl Iterator<Item = (&'static str, String)> {
        let release = release.map(|release| ("ZIRBANA_RELEASE", release.to_string()));
        let own = iter::once(("ZIRBANA_PROCESS", Address::from(&self.reference()).to_string())).chain(release);
        own.filter(|(variable, _)| !self.configuration.variables.contains_key(*variable))
    }

    pub(super) fn defaults(&self) -> impl Iterator<Item = (&'static str, String)> {
        let Configuration { site, variables, .. } = self.configuration;
        let port = self.app.serving_port(self.process);
        let served = site.iter().flat_map(move |_| iter::once(("SERVER_ROOT", "/public".to_owned())).chain(port.map(|port| ("SERVER_PORT", port.to_string()))));
        port.map(listening).into_iter().chain(served).filter(|(variable, _)| !variables.contains_key(*variable))
    }

    pub(super) fn instrumentation(&self, service: &ServiceIdentity) -> impl Iterator<Item = (String, String)> {
        let Configuration { site, exporter, variables, .. } = self.configuration;
        let described = site.is_none().then(|| instrumentation(service, exporter, &self.app.source));
        described.into_iter().flatten().filter(|(variable, _)| !variables.contains_key(variable.as_str()))
    }
}

// --- [COPIES]

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub reference: ProcessReference,
    pub target: Option<ComputeTarget>,
    pub replica: Option<NonZero<usize>>,
    pub copies: NonZero<usize>,
    pub id: String,
    pub release: Option<Uuid>,
    pub port: Option<NonZero<u16>>,
    #[schemars(with = "String")]
    pub image: Digest,
    #[schemars(with = "Option<String>")]
    pub endpoint: Option<SocketAddr>,
}

impl fmt::Display for Launch {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { reference, replica, image, endpoint, .. } = self;
        write!(out, "{reference}")?;
        replica.iter().try_for_each(|replica| write!(out, " replica {replica}"))?;
        write!(out, " ready")?;
        endpoint.iter().try_for_each(|endpoint| write!(out, " at {endpoint}"))?;
        write!(out, " ({image})")
    }
}

impl From<&Launch> for Replica {
    fn from(Launch { reference, target, replica, .. }: &Launch) -> Self { Self { owner: reference.into(), target: target.clone(), number: *replica } }
}

pub(crate) struct Started {
    pub ready: Vec<Launch>,
    pub failed: Vec<DeploymentError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Presence {
    pub is_active: bool,
    pub started: Option<Timestamp>,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Resumed {
    pub id: String,
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    pub is_ready: bool,
}

// --- [TASKS]

#[derive(Debug)]
pub(crate) enum Progress {
    Waiting,
    Running,
    Exited(Exit),
    Missing,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Exited { exit: Exit, timed_out: bool },
    Refused { reason: String },
    Retired,
    Missing,
}

pub(crate) struct Output {
    pub name: String,
    pub text: String,
}

// --- [PLATFORMS]

#[derive(Debug, thiserror::Error)]
#[error("{on} misses {missing}")]
pub(crate) struct Unprepared {
    pub on: ComputeTarget,
    pub missing: Address,
}

pub(crate) struct Supply<'run> {
    pub version: Version<'run>,
    pub paths: BTreeMap<Address, Path<Address>>,
    pub credentials: BTreeSet<Generation>,
}

pub(crate) trait Platform {
    fn placement(&self) -> &Placement;

    fn evidence(&self) -> Evidence;

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Connectivity<'held>;

    fn running(&self, on: &ComputeTarget) -> Option<BTreeSet<&str>>;

    fn booted(&self, on: &ComputeTarget) -> Option<Timestamp>;

    async fn runtime<'held>(&'held self, on: &ComputeTarget, claim: &'held Claim) -> Result<Runtime<'held>, DeploymentError>;

    async fn supply<T>(
        &self,
        state: &Snapshot,
        copy: (&ProcessReference, &ReleaseVersion<'_>, &ComputeTarget),
        work: impl AsyncFnOnce(Supply<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError>;
}

// --- [RUNTIMES]

pub(crate) enum Runtime<'run> {
    Machine(DockerRuntime<'run>),
    Cluster(PodRuntime<'run>),
}

#[derive(Clone, Copy)]
pub(crate) enum Attempts<'run> {
    Machine(&'run Docker),
    Cluster(&'run Namespace),
}

impl Runtime<'_> {
    pub(crate) fn target(&self) -> Option<ComputeTarget> {
        match self {
            Self::Machine(docker) => docker.machine.cloned().map(ComputeTarget::Machine),
            Self::Cluster(pods) => Some(pods.cluster.clone().into()),
        }
    }

    pub(crate) const fn attempts(&self) -> Attempts<'_> {
        match self {
            Self::Machine(docker) => Attempts::Machine(&docker.docker),
            Self::Cluster(pods) => Attempts::Cluster(&pods.namespace),
        }
    }

    pub(crate) async fn start(&self, version: &Version<'_>, copies: usize) -> Result<Started, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.start(version, copies).await,
            Self::Cluster(pods) => Err(pods.refuse("runs copies of a release alone")),
        }
    }

    pub(crate) async fn prepare(&self, version: &Version<'_>) -> Result<String, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.prepare(version).await,
            Self::Cluster(pods) => pods.prepare(version).await,
        }
    }

    // --- [COPIES]

    pub(crate) async fn reserve(&self, version: &Version<'_>, copies: usize) -> Result<(), DeploymentError> {
        match self {
            Self::Machine(docker) => docker.reserve(version, copies).await,
            Self::Cluster(_) => Ok(()),
        }
    }

    pub(super) async fn occupied_ports(&self) -> Result<BTreeSet<NonZero<u16>>, DeploymentError> {
        match self {
            Self::Machine(docker) => Ok(docker.docker.occupied_ports().await?),
            Self::Cluster(_) => Ok(BTreeSet::new()),
        }
    }

    pub(super) fn members(&self, on: (&ComputeTarget, &BTreeSet<NonZero<u16>>), run: &Run<()>, version: (Uuid, &BTreeSet<Uuid>), copies: usize, state: &Snapshot) -> BTreeMap<String, Member> {
        match self {
            Self::Machine(docker) => docker.members(on, run, version, copies, state),
            Self::Cluster(pods) => pods.members(on.0, run, version, copies),
        }
    }

    pub(super) async fn fitting(&self, copy: Option<&String>, run: &Run<()>, release: &ReleaseVersion<'_>) -> Result<Option<usize>, DeploymentError> {
        match self {
            Self::Machine(_) => Ok(None),
            Self::Cluster(pods) => pods.fitting(copy, run, release).await,
        }
    }

    pub(super) async fn find(&self, copy: &str) -> Result<Option<Presence>, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.find(copy).await,
            Self::Cluster(pods) => pods.find(copy).await,
        }
    }

    pub(super) async fn run(&self, version: &Version<'_>, name: &str, member: &Member) -> Result<Resumed, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.run(version, name, member).await,
            Self::Cluster(pods) => pods.run(version, name, member).await,
        }
    }

    pub(super) async fn resume(&self, copy: &str, member: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.resume(copy, until).await,
            Self::Cluster(pods) => pods.resume(copy, member, until).await,
        }
    }

    pub(super) async fn adopt(&self, version: &Version<'_>, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.adopt(version, name, member, applies).await,
            Self::Cluster(pods) => boxed(|| pods.adopt(version, name, member, applies)).await,
        }
    }

    pub(super) async fn backend(
        &self,
        copy: &str,
        (on, port, protocol): (&ComputeTarget, NonZero<u16>, Protocol),
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Backend, DeploymentError> {
        match self {
            Self::Machine(docker) => docker.backend(copy, (on, port, protocol), places, connectivity).await,
            Self::Cluster(pods) => pods.backend(copy, (port, protocol), places, connectivity).await,
        }
    }

    pub(crate) async fn stop(&self, copy: &str) -> Result<(), DeploymentError> {
        match self {
            Self::Machine(docker) => docker.stop(copy).await,
            Self::Cluster(pods) => pods.discard(copy).await,
        }
    }

    pub(crate) async fn discard(&self, copy: &str) -> Result<(), DeploymentError> {
        match self {
            Self::Machine(docker) => docker.discard(copy).await,
            Self::Cluster(pods) => pods.discard(copy).await,
        }
    }
}

impl Attempts<'_> {
    pub(crate) async fn supervise(self, attempt: &str, limit: Option<Duration>, before_start: impl AsyncFnOnce() -> Result<Dispatch, DeploymentError>) -> Result<Outcome, DeploymentError> {
        match self {
            Self::Machine(docker) => container::supervise(docker, attempt, limit, before_start).await,
            Self::Cluster(namespace) => pods::supervise(namespace, attempt, limit, before_start).await,
        }
    }

    pub(crate) async fn progress(self, attempt: &str) -> Result<Progress, DeploymentError> {
        match self {
            Self::Machine(docker) => container::progress(docker, attempt).await,
            Self::Cluster(namespace) => pods::progress(namespace, attempt).await,
        }
    }

    pub(crate) async fn output(self, attempt: &str, lines: usize) -> Result<Option<Output>, DeploymentError> {
        match self {
            Self::Machine(docker) => container::output(docker, attempt, lines).await,
            Self::Cluster(namespace) => pods::output(namespace, attempt, lines).await,
        }
    }

    pub(crate) async fn discard(self, attempt: &str) -> Result<(), DeploymentError> {
        match self {
            Self::Machine(docker) => Ok(docker.stop_and_remove(attempt).await?),
            Self::Cluster(namespace) => pods::discard(namespace, attempt).await,
        }
    }
}
