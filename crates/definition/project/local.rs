use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use crate::app::App;
use crate::container::{Container, Volume};
use crate::daemon::Daemon;
use crate::environment::{check_workloads, declared};
use crate::errors::{Refusal, Site, Subject, listed};
use crate::hosting::{Instance, SelfHostedService, check_instances};
use crate::project::Declaration;
use crate::quantities::Size;
use crate::reference::Address;
use crate::resource::postgres;
use crate::schema::{builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Development configuration for the computer running the engine.", transform = builder(&[]))]
pub struct Local {
    #[schemars(description = "Overrides for default self-hosted service implementations on the development computer.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Named local service instances. Individual requests without an assignment get their own instance.")]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Docker startup and macOS Linux guest settings.")]
    pub docker: Docker = Docker { .. },
    #[schemars(description = "Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Docker volumes that outlive the containers using them.")]
    pub volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Containers to run on the development computer.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the development computer's service manager.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

impl Local {
    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let root = Site::from(Subject::Local);
        declared!(self, root, instances, volumes, containers, daemons)
    }
}

#[record(Copy, Default)]
#[schemars(description = "Configuration for Docker on the development computer.")]
pub struct Docker {
    #[schemars(description = "Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory for the Linux guest on macOS. Omit to use Lima's default.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Automatic Docker startup policy. Omit to start Docker on first use.")]
    pub start: Option<DockerStart> = None,
}

#[words]
#[schemars(description = "Automatic Docker startup policy for the development computer.")]
pub enum DockerStart {
    #[schemars(description = "Start when the user signs in.")]
    Login,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(local: &Local, apps: &[App]) -> Vec<Refusal> {
    let root = Site::from(Subject::Local);
    let instances = check_instances(&root, &local.instances, &local.volumes, apps, |app| apps.iter().all(|held| held.id != *app).then(|| format!("`{app}` is not declared")));
    let hosted = root.rows("instances", &local.instances).filter(|(_, instance)| instance.hosted.is_some());
    let hosted = hosted.map(|(at, instance)| at.key("hosted").refuse(format!("`{}` runs on this computer. Omit `hosted`, or declare the instance in an environment", instance.id)));
    let placed = root.rows("volumes", &local.volumes).filter(|(_, volume)| volume.on.is_some());
    let placed = placed.map(|(at, volume)| at.key("on").refuse(format!("`{}` is on this computer, and `local` has no machines. Omit `on`", volume.id)));
    let services = listed(&root.key("selfHosted"), &local.self_hosted);
    check_workloads(&root, &local.containers, &local.daemons).chain(instances).chain(hosted).chain(placed).chain(services).collect()
}
