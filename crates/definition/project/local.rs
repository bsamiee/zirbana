use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::Environment;
use crate::hosting::{Instance, SelfHostedService};
use crate::literal;
use crate::overrides::Override;
use crate::quantities::Size;
use crate::reference::LOCAL;
use crate::schema::{builder, record, words};
use crate::secrets::{Source, Sources};
use crate::values::SettingValue;
use crate::volume::Volume;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, crate::Rewrite)]
#[serde(from = "Configuration", into = "Configuration")]
pub struct Local {
    pub environment: Environment,
    pub docker: Docker,
}

impl Default for Local {
    fn default() -> Self { Configuration { .. }.into() }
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

#[record(Default)]
#[schemars(rename = "Local", description = "Development configuration for the computer running the engine.", transform = builder(&[]))]
pub(crate) struct Configuration {
    #[schemars(description = "Source of application values on this computer. Omit to inherit the backend's application source.")]
    secrets: Option<Source> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations on the development computer.")]
    self_hosted: BTreeSet<SelfHostedService> = BTreeSet::new(),
    #[schemars(description = "Named local service instances. Individual requests without an assignment get their own instance.")]
    instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Named volumes held by the development computer's Docker engine.")]
    volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Docker startup and macOS Linux guest settings.")]
    docker: Docker = Docker { .. },
    #[schemars(description = "Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.")]
    postgres: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[schemars(description = "Settings of one app that differ here, and the objects its requests are bound to.")]
    overrides: Vec<Override> = Vec::new(),
    #[schemars(description = "Containers to run on the development computer.")]
    containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the development computer's service manager.")]
    daemons: Vec<Daemon> = Vec::new(),
}

impl From<Configuration> for Local {
    fn from(Configuration { secrets, self_hosted, instances, volumes, docker, postgres, overrides, containers, daemons }: Configuration) -> Self {
        let secrets = Sources { application: secrets, .. };
        Self { environment: Environment { id: literal!(Name, LOCAL).into(), postgres, volumes, secrets, self_hosted, instances, overrides, containers, daemons, .. }, docker }
    }
}

impl From<Local> for Configuration {
    fn from(Local { environment, docker }: Local) -> Self {
        let Environment { secrets, self_hosted, instances, volumes, postgres, overrides, containers, daemons, .. } = environment;
        Self { secrets: secrets.application, self_hosted, instances, volumes, docker, postgres, overrides, containers, daemons }
    }
}
