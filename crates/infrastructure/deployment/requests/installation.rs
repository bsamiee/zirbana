use core::num::NonZero;

use zirbana::machine::Ssh;
use zirbana::names::{self, Domain, Folder, Name, UserName};

use super::{At, Unary, operations, request};
use crate::DeploymentError;
use crate::definition::Language;
use crate::definition::starter::Remote;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(Project::Directory)]
pub struct Init {
    #[arg(long, help = "Backend name, using the directory name when omitted")]
    pub name: Option<Name>,
    #[arg(long, value_enum, help = "Definition language, using the one that all discovered projects share when omitted")]
    pub language: Option<Language>,
    #[arg(long, help = "Select an app by its project folder or manifest path within the directory")]
    pub app: Option<Folder>,
    #[arg(long, help = "Listening port of the only selected app")]
    pub port: Option<NonZero<u16>>,
    #[command(flatten)]
    #[schemars(description = "The machine to deploy to")]
    pub remote: Option<DeploymentServer>,
}

#[request]
pub struct DeploymentServer {
    #[arg(long, required = false, help = "SSH hostname or IP address of the deployment machine")]
    pub host: names::Host,
    #[arg(long, requires = "host", help = "SSH login user of the deployment machine")]
    pub user: Option<UserName>,
    #[arg(long, requires = "host", help = "SSH port of the deployment machine")]
    pub ssh_port: Option<NonZero<u16>>,
    #[arg(long, requires = "host", help = "Environment name, using production when omitted")]
    pub environment: Option<Name>,
    #[arg(long, requires_all = ["host", "port"], help = "Public HTTP hostname whose DNS record you manage")]
    pub domain: Option<Domain>,
}

impl Unary for Init {
    type Answer = Installation;

    async fn answer(self, at: At<'_, Self>) -> Result<Installation, DeploymentError> {
        let Self { name, language, app, port, remote } = self;
        let remote = remote.map(|DeploymentServer { host, user, ssh_port, environment, domain }| {
            let environment = environment.unwrap_or_else(|| zirbana::literal!(Name, "production")).try_into()?;
            Ok::<_, DeploymentError>(Remote { ssh: Ssh { host, user, port: ssh_port }, environment, domain })
        });
        at.host.initialize(at.run, name, language, app.as_deref(), port, remote.transpose()?).await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    init: Create Init, "Discover apps and write a backend definition";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::definition::starter::Installation;
