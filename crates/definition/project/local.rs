use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use crate::hosting::{Instance, SelfHostedService};
use crate::overrides::Override;
use crate::quantities::Size;
use crate::schema::{builder, record, words};
use crate::secrets::Source;
use crate::values::SettingValue;
use crate::{container::Container, daemon::Daemon, volume::Volume};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Development configuration for the computer running the engine.", transform = builder(&[]))]
pub struct Local {
    #[schemars(description = "Source of application values on this computer. Omit to inherit the backend's application source.")]
    pub secrets: Option<Source> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations on the development computer.")]
    pub self_hosted: BTreeSet<SelfHostedService> = BTreeSet::new(),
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
