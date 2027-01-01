#![feature(array_try_map, default_field_values, deref_patterns, type_changing_struct_update)]

use zirbana_accounts_tests::{Cloud, Outcome, google_key, online};
use zirbana_declarations::{Capacity, Machine, MachineConnection, machine, ssh, ssh_agent};

use crate::environments::WithImage;

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod aliases;
mod cleanup;
mod connections;
mod controllers;
mod definition;
mod delivery;
mod docker;
mod entrances;
mod environments;
mod failures;
mod filesystems;
mod fixtures;
mod grants;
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
