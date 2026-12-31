use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use oci_spec::image::Digest;
use serde::{Deserialize, Deserializer, Serialize};
use zirbana::quantities::Duration;
use zirbana::reference::ComputeTarget;
use zirbana::schedule::{Overlap, Schedule};
use zirbana_docker::ContainerSpec;
use zirbana_docker::containers::Provenance;
use zirbana_service_manager::{Activation, Service, ServiceError, ServiceId, ServiceManager, Trigger};

use super::workloads::Generation;
use super::{Infrastructure, Rewrite};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXECUTABLES]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Executable {
    Container(#[serde(serialize_with = "ContainerSpec::serialize", deserialize_with = "container")] Arc<ContainerSpec>),
    Daemon(Box<Daemon>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Daemon {
    #[serde(with = "Service")]
    pub service: Service,
    pub program: Program,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Program {
    Installed,
    Uploaded,
    Retained([u8; 32]),
}

impl Daemon {
    pub(crate) fn invocation(&self, name: String, limit: Option<Duration>) -> Service {
        let id = ServiceId::new(name, self.service.id.scope);
        let trigger = match self.service.trigger.clone() {
            Trigger::Continuous { restart, attempts, readiness, watchdog, reload, .. } => Trigger::Continuous { restart, attempts, readiness, watchdog, reload, retain_exit: true },
            scheduled @ Trigger::Schedule { .. } => scheduled,
        };
        Service { id, start: Activation::OnRequest, runtime_limit: limit.map(Into::into), trigger, ..self.service.clone() }
    }
}

// --- [REGISTRATIONS]

#[derive(Clone, PartialEq, Serialize, Deserialize, derive_more::Debug, Rewrite)]
pub struct Registration {
    pub registered: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub credentials: BTreeSet<Generation>,
    pub target: Option<ComputeTarget>,
    pub schedule: Option<Schedule>,
    pub timeout: Option<Duration>,
    #[debug(skip)]
    pub executable: Executable,
}

impl Registration {
    pub(crate) fn container(target: Option<ComputeTarget>, schedule: Option<Schedule>, timeout: Option<Duration>, spec: ContainerSpec) -> Self {
        let executable = Executable::Container(Arc::new(ContainerSpec { provenance: Provenance { labels: BTreeMap::new(), ..spec.provenance }, ..spec }));
        Self { registered: Timestamp::now(), credentials: BTreeSet::new(), target, schedule, timeout, executable }
    }

    pub(crate) fn daemon(services: &ServiceManager, target: Option<ComputeTarget>, schedule: Schedule, timeout: Option<Duration>, service: &Service) -> Result<Self, ServiceError> {
        let working_directory = service.working_directory.clone().unwrap_or_else(|| services.folders(service.id.scope).working.clone());
        let program = service.upload.as_ref().map_or(Program::Installed, |_| Program::Uploaded);
        let service = Service { program: services.program_path(service)?, working_directory: Some(working_directory), upload: None, files: BTreeMap::new(), ..service.clone() };
        let executable = Executable::Daemon(Box::new(Daemon { service, program }));
        Ok(Self { registered: Timestamp::now(), credentials: BTreeSet::new(), target, schedule: Some(schedule), timeout, executable })
    }

    pub(crate) fn continued(self, former: Option<&Self>) -> Self {
        let continued = former.filter(|former| former.schedule.as_ref().map(|schedule| &schedule.cron) == self.schedule.as_ref().map(|schedule| &schedule.cron));
        Self { registered: continued.map_or(self.registered, |former| former.registered), ..self }
    }

    // --- [QUESTIONS]

    pub(crate) fn revision(&self) -> Option<&Digest> {
        match &self.executable {
            Executable::Container(spec) => spec.revision.as_ref().map(|revision| &revision.digest),
            Executable::Daemon(_) => None,
        }
    }

    pub(crate) fn overlap(&self) -> Overlap { self.schedule.as_ref().map_or(Overlap::Allow, |schedule| schedule.overlap) }
}

zirbana::Rewrite! { Infrastructure: Executable }

// --- [OPERATIONS] ----------------------------------------------------------------------

fn container<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Arc<ContainerSpec>, D::Error> { ContainerSpec::deserialize(deserializer).map(Arc::new) }
