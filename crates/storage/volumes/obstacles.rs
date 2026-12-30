use core::{iter, net::IpAddr};
use std::collections::BTreeSet;
use std::path::PathBuf;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::facts::Distribution;
use zirbana_machine::packages::PackageManager;
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::ExitStatus;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SYSTEMD: &str = "test -d /run/systemd/system";

pub(crate) const PRIVILEGES: &str = r#"read -r _ outside _ </proc/self/uid_map && test "$outside" = 0 && unshare --mount true"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum Obstacle {
    #[display("no package manager of {distribution} is known")]
    Distribution { distribution: String },
    #[display("{distribution} has no package {package}")]
    Package { distribution: String, package: String },
    #[display("{package} is {version}, and {oldest} is the first with a stable server scope")]
    Release { package: String, version: String, oldest: String },
    #[display("systemd does not run there")]
    Systemd,
    #[display("root has no rights over the kernel, as in a container without privileges")]
    Privileges,
    #[display("the kernel has no module `{module}`")]
    Module { module: String },
    #[display("`/` is an overlay, which no kernel exports, so no client could reach a folder below it")]
    Overlay,
    #[display("the kernel has no TLS handshake for NFS")]
    Handshake,
    #[display("`{}` already gives `tlshd` a certificate", settings.display())]
    Identity { settings: PathBuf },
    #[display("`{}` already exports files through the same NFS server", file.display())]
    Exports { file: PathBuf },
    #[display("{owner} exports to {} with another transport, and a client has one connection to a server. Choose the same transport, or other clients", clients.iter().format(", "))]
    Transport { owner: Uuid, clients: BTreeSet<IpAddr> },
    #[display("{} are still connected over the former transport. Unmount there first", clients.iter().format(", "))]
    Connected { clients: BTreeSet<IpAddr> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn unmet<const CHECKS: usize>(root: &Machine, checks: [(&str, Obstacle); CHECKS]) -> Result<Vec<Obstacle>, MachineError> {
    let outputs = root.batch(checks.each_ref().map(|(command, _)| *command)).await?;
    Ok(iter::zip(checks, outputs).filter(|(_, output)| output.status != ExitStatus::Exited(0)).map(|((_, obstacle), _)| obstacle).collect())
}

pub(crate) async fn offered(machine: &Machine, name: fn(PackageManager) -> &'static str) -> Result<Result<(String, String), Obstacle>, MachineError> {
    let distribution = Distribution::observe(machine).await?;
    match distribution.package_manager().map(name) {
        None => Ok(Err(Obstacle::Distribution { distribution: distribution.to_string() })),
        Some(package) => {
            let offer = machine.package_versions(&[package]).await?.pop_first();
            Ok(offer.ok_or_else(|| Obstacle::Package { distribution: distribution.to_string(), package: package.to_owned() }))
        }
    }
}
