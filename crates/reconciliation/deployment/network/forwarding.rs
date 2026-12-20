use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use jiff::Timestamp;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::network::Attachment;

use super::{latest, ownership, receive, refuse};
use crate::error::DeploymentError;

// --- [KERNEL] --------------------------------------------------------------------------

pub(super) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    connections: &BTreeMap<Name, Connection>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    for network in &environment.networks {
        let routes = network.subnets.iter().flat_map(|subnet| &subnet.routes);
        let forwarding = zirbana_document::error::grouped::<_, _, BTreeSet<_>>(routes.map(|route| (route.via.clone(), [kernel(route.to)])));
        let owner = ownership(backend, environment, network);
        for (id, keys) in forwarding {
            let name = id.name();
            if attachments.get(name).is_none_or(|attachment| !attachment.forwarding) {
                continue;
            }
            let ssh = connections.get(name).ok_or_else(|| refuse(name, "the gateway cannot be reached to configure its guest kernel"))?;
            let enabled = active(ssh, &keys).await?;
            let target = OperationTarget::GuestForwarding(id.clone());
            let prior = latest(state, &target).filter(|(_, held)| held.outcome().is_none()).map(|(attempt, _)| attempt.clone());
            let identity = state
                .servers
                .get(name)
                .and_then(|allocation| allocation.immutable_id.as_deref().or(allocation.id.as_deref()))
                .ok_or_else(|| refuse(name, "the gateway has no recorded native identity"))?
                .to_owned();
            match (prior, enabled) {
                (None, true) => continue,
                (prior, _) => {
                    let operation = prior.unwrap_or_else(|| OperationId { revision, target, action: OperationAction::Attach });
                    lock.intend(state, &operation, Timestamp::now(), Some(id.clone())).await?;
                    receive(state, lock, &operation, identity.clone(), &(&keys, enabled)).await?;
                    match enabled {
                        true => (),
                        false => {
                            let file = format!("/etc/sysctl.d/{owner}.conf");
                            let body = keys.iter().map(|key| format!("{key} = {}\n", u8::from(true))).collect::<String>();
                            ssh.exec(["tee", &file], body.as_bytes(), Privilege::Root).await?;
                            ssh.exec(["sysctl", "-p", &file], &[], Privilege::Root).await?;
                            active(ssh, &keys).await?.ok_or_else(|| refuse(name, "the guest did not enable its requested forwarding families"))?;
                        }
                    }
                    receive(state, lock, &operation, identity, &(&keys, true)).await?;
                    lock.finish(state, &operation, OperationOutcome::Applied, Timestamp::now()).await?;
                }
            }
        }
    }
    Ok(())
}

const fn kernel(prefix: IpNet) -> &'static str {
    match prefix {
        IpNet::V4(_) => "net.ipv4.ip_forward",
        IpNet::V6(_) => "net.ipv6.conf.all.forwarding",
    }
}

async fn active(ssh: &Connection, keys: &BTreeSet<&str>) -> Result<bool, DeploymentError> {
    let reply = ssh.exec(["sysctl", "-n"].into_iter().chain(keys.iter().copied()), &[], Privilege::Root).await?;
    Ok(reply.split(|byte| byte.is_ascii_whitespace()).filter(|token| !token.is_empty()).eq(core::iter::repeat_n(b"1".as_slice(), keys.len())))
}
