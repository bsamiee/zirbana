#![feature(array_try_map, default_field_values, deref_patterns, type_changing_struct_update)]

use zirbana_accounts_tests::{Cloud, Outcome, google_key, online};
use zirbana_declarations::{Backend, Capacity, Machine, MachineConnection, machine, ssh, ssh_agent};
use zirbana_deployment::Context;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::{Review, drift, report};
use zirbana_project_tests::document;

use crate::environments::{Checkout, WithImage, runtime};
use crate::suppliers::suppliers;

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod aliases;
mod cleanup;
mod connections;
mod controllers;
mod daemons;
mod definition;
mod delivery;
mod entrances;
mod environments;
mod failures;
mod filesystems;
mod fixtures;
mod grants;
mod guest;
#[cfg(target_os = "linux")]
mod host;
mod names;
mod ownership;
mod plan;
mod progress;
mod provisioning;
mod releases;
mod replication;
mod requests;
mod restores;
mod retirement;
mod rotation;
mod services;
mod state;
mod suppliers;
mod volumes;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Checkout {
    pub(crate) fn declaring(backend: &Backend) -> Outcome<Self> { Ok(Self::of(document(backend)?)?) }

    pub(crate) fn with_suppliers(backend: &Backend, run: impl AsyncFnOnce(Self) -> Outcome) -> Outcome { supplied(suppliers(|_| ()), async || run(Self::declaring(backend)?).await) }

    pub(crate) async fn planned(&self, apps: &Apps) -> Result<report::Plan, DeploymentError> {
        self.operate("plan", async |operator| Ok(operator.plan(&operator.intended(apps).await?, Review::default()).await?.plan)).await
    }

    pub(crate) async fn drift(&self) -> Result<drift::Report, DeploymentError> { self.operate("drift", async |operator| operator.drift().await).await }

    pub(crate) fn local(&self) -> Result<report::Plan, DeploymentError> {
        let socket = format!("unix://{}", self.host.home.join("docker.sock").display());
        let planning = async {
            let run = Run::new("plan", self.host.started);
            Context::new(&run, &self.host, &self.document).plan_checkout().await
        };
        temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(socket))], || runtime()?.block_on(Box::pin(planning)))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SUPPLIERS]

pub(crate) fn supplied(cloud: impl Cloud + 'static, run: impl AsyncFnOnce() -> Outcome) -> Outcome {
    let logins = [
        ("AWS_ACCESS_KEY_ID", Some("trial".to_owned())),
        ("AWS_SECRET_ACCESS_KEY", Some("trial".to_owned())),
        ("AZURE_ACCESS_TOKEN", Some("token".to_owned())),
        ("AZURE_AUTHORITY_HOST", Some("login.microsoftonline.com".to_owned())),
        ("CLOUDFLARE_API_TOKEN", Some("token".to_owned())),
        ("DIGITALOCEAN_TOKEN", Some("token".to_owned())),
        ("GOOGLE_SERVICE_ACCOUNT_JSON", Some(google_key("shop")?)),
        ("HOSTINGER_API_TOKEN", Some("token".to_owned())),
        ("NEON_API_KEY", Some("token".to_owned())),
        ("SSH_AUTH_SOCK", None),
        ("SYNC_TOKEN", Some("token".to_owned())),
    ];
    temp_env::with_vars(logins, || online(WithImage(cloud), async |_| run().await))
}

pub(crate) fn server(name: &str, capacity: impl Into<Capacity>) -> Machine { machine(name, capacity).connection(MachineConnection::new().identity(ssh_agent())) }

pub(crate) fn unprivileged() -> MachineConnection { MachineConnection::new().user("deploy").identity(ssh_agent()) }

pub(crate) fn closed(name: &str) -> Machine { server(name, ssh("127.0.0.1").port(1)) }
