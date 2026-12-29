use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use crate::environment::{check_workloads, declared};
use crate::errors::{Refusal, Site, Subject, listed};
use crate::hosting::{Instance, SelfHostedService, check_instances};
use crate::overrides::{self, Binding, Override};
use crate::project::{Declaration, DeclarationIndex, Document};
use crate::quantities::Size;
use crate::reference::{Address, Id, Kind};
use crate::resource::postgres::check_settings;
use crate::schema::{builder, record, words};
use crate::secrets::Source;
use crate::values::{Evaluation, SettingValue};
use crate::volume::{self, Volume};
use crate::{app::App, container::Container, daemon::Daemon};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Development configuration for the computer running the engine.", transform = builder(&[]))]
pub struct Local {
    #[schemars(description = "Source of application values on this computer. Omit to inherit the backend's application source.")]
    pub secrets: Option<Source> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations on the development computer.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Named local service instances. Individual requests without an assignment get their own instance.")]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Named volumes held by the development computer's Docker engine.")]
    pub volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Docker startup and macOS Linux guest settings.")]
    pub docker: Docker = Docker { .. },
    #[schemars(description = "Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[schemars(description = "Settings of one app that differ here, and the objects its requests are bound to.")]
    pub overrides: Vec<Override> = Vec::new(),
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

pub(crate) fn check<'document>(evaluation: &Evaluation<'document>, declared: &Evaluation<'document>, index: &DeclarationIndex<'document, Id<{ Kind::App }>, App>) -> Vec<Refusal> {
    let (Document { local, apps, .. }, root) = (evaluation.view.document, &evaluation.site);
    let granted = root.rows("overrides", &local.overrides).flat_map(|(at, row)| row.resources.iter().map(move |(key, binding)| (at.keys(&["resources", key.as_ref()]), binding)));
    let granted = granted
        .filter(|(_, binding)| matches!(binding, Binding::Granted(_)))
        .map(|(at, _)| at.refuse("a development computer holds no object of another environment. State an `endpoint`, or omit it to run one here"));
    let instances = check_instances(root, &local.instances, apps, |app| index.find(app).err());
    let hosted = root.rows("instances", &local.instances).filter(|(_, instance)| instance.hosted.is_some());
    let hosted = hosted.map(|(at, instance)| at.key("hosted").refuse(format!("`{}` runs on this computer. Omit `hosted`, or declare the instance in an environment", instance.id)));
    let services = listed(&root.key("selfHosted"), &local.self_hosted);
    check_workloads(root, &local.containers, &local.daemons)
        .chain(instances)
        .chain(hosted)
        .chain(services)
        .chain(volume::check(evaluation))
        .chain(check_settings(root.key("postgres"), &local.postgres))
        .chain(overrides::check((evaluation, declared), &local.overrides, |app| index.find(app)))
        .chain(granted)
        .collect()
}
