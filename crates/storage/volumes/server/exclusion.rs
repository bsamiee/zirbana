use core::{net::IpAddr, time::Duration};
use std::collections::BTreeMap;
use std::path::Path;

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::ActiveState;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::Units;

use super::record::{Disk, Exclusion, Record};
use super::table::Table;
use super::{LOCK, SERVER, Session, service};
use crate::errors::ServerError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn exclude(machine: &Machine, request: Uuid, directory: &Path, clients: &NEBTreeSet<IpAddr>, within: Duration) -> Result<Exclusion, ServerError> {
    let root = machine.root();
    let excluding = async {
        let not_exported = || ServerError::NotExported { directory: directory.to_owned() };
        let record = Record::read(&root).await?.ok_or_else(not_exported)?;
        let exported = record.directory(directory).ok_or_else(not_exported)?.clone();
        let path = directory.strip_prefix(&exported.disk.mount).map_err(|_| not_exported())?;
        let exclusion = Exclusion { request, filesystem: exported.disk.filesystem, directory: path.to_owned(), clients: clients.clone() };
        let excluded = |exclusions: BTreeMap<Uuid, Exclusion>| exclusions.into_iter().chain([(request, exclusion.clone())]).collect::<BTreeMap<_, _>>();
        let (record, table) = revise(&root, record, &exported.disk, excluded).await?;
        table.require_closed(&record, [(&directory.to_owned(), &exported)])?;
        end_sessions(&root, clients).await?;
        Ok(exclusion)
    };
    let outcome = timeout(within, root.while_locked(Path::new(LOCK), excluding, ServerError::from)).await;
    let operation = || format!("the exclusion of {} from `{}`", clients.iter().format(", "), directory.display());
    outcome.map_err(|_| MachineError::Timeout { host: root.host().into_owned(), operation: operation() })?
}

impl Exclusion {
    pub async fn lift(&self, machine: &Machine) -> Result<(), ServerError> {
        let root = machine.root();
        let lifting = async {
            let not_exported = || ServerError::NotExported { directory: self.directory.clone() };
            let record = Record::read(&root).await?.ok_or_else(not_exported)?;
            let mut disks = record.owners.values().flat_map(|exported| exported.directories.values()).map(|directory| &directory.disk);
            let disk = disks.find(|disk| disk.filesystem == self.filesystem).ok_or_else(not_exported)?.clone();
            let lifted = |exclusions: BTreeMap<Uuid, Self>| exclusions.into_iter().filter(|(request, _)| *request != self.request).collect::<BTreeMap<_, _>>();
            let (record, table) = revise(&root, record, &disk, lifted).await?;
            table.require_open(&record, |directory| directory.starts_with(&disk.mount))
        };
        root.while_locked(Path::new(LOCK), lifting, ServerError::from).await
    }
}

async fn revise(root: &Machine, record: Record, disk: &Disk, change: impl FnOnce(BTreeMap<Uuid, Exclusion>) -> BTreeMap<Uuid, Exclusion>) -> Result<(Record, Table), ServerError> {
    Disk::attached(root, [disk]).await?.contains(disk).ok_or_else(|| record.detached(disk))?;
    let exclusions = change(Disk::excluded(root, [disk]).await?);
    root.place([disk.exclude(root, &exclusions)?]).await?;
    let others = record.exclusions.into_iter().filter(|(_, exclusion)| exclusion.filesystem != disk.filesystem);
    let record = Record { exclusions: others.chain(exclusions).collect(), ..record };
    root.place([record.file(root)?]).await?;
    root.place([record.exports()]).await?;
    let table = Table::refresh(root).await?;
    Ok((record, table))
}

async fn end_sessions(root: &Machine, clients: &NEBTreeSet<IpAddr>) -> Result<(), ServerError> {
    const EXPIRE: &str = r#"
        for client do
            test ! -e "$client/ctl" || printf 'expire\n' >"$client/ctl" || test ! -e "$client/ctl" || exit
        done"#;
    let units = Units::connect(root, Scope::System).await?;
    if matches!(units.status(&service(SERVER)).await?.active, None | Some(ActiveState::Inactive | ActiveState::Failed)) {
        return Ok(());
    }
    units.restart_alone(&service("nfs-mountd")).await?;
    root.exec(shell("exec exportfs -f")).await?;
    let versions = root.exec(["cat", "/proc/fs/nfsd/versions"]).await?;
    let versions = String::from_utf8_lossy(&versions).trim_ascii().to_owned();
    let has_sessions = versions.split_ascii_whitespace().contains(&"-4.0") && !versions.split_ascii_whitespace().any(|version| matches!(version, "+2" | "+3"));
    has_sessions.ok_or(ServerError::Sessionless { versions })?;
    let sessions = Session::observe(root).await?;
    let folders = sessions.into_iter().filter(|(_, client, _)| clients.contains(client)).map(|(folder, ..)| folder).collect::<Vec<_>>();
    root.exec(shell(EXPIRE).args(folders)).await?;
    Ok(())
}
