use core::{iter, net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::ActiveState;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::Units;

use super::record::{Disk, Record};
use super::table::Table;
use super::{LOCK, SERVER, Session, service};
use crate::errors::VolumeError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn exclude(machine: &Machine, owner: Uuid, client: &str, addresses: &NEBTreeSet<IpAddr>, within: Duration) -> Result<(), VolumeError> {
    let root = machine.root();
    let excluding = async {
        let record = Record::read(&root).await?.ok_or(VolumeError::NotExported { owner })?;
        let (record, files) = revised(&root, record, owner, |clients| drop(clients.insert(client.to_owned(), addresses.clone()))).await?;
        root.place([record.file()?]).await?;
        root.place(files).await?;
        root.place([record.exports()]).await?;
        Table::refresh(&root).await?.require_closed(&record, None, |directory| directory.owner == owner)?;
        end_sessions(&root, addresses).await
    };
    let outcome = timeout(within, root.while_locked(LOCK, excluding)).await;
    let operation = || format!("the exclusion of {}", addresses.iter().format(", "));
    outcome.map_err(|_| MachineError::Timeout { host: root.host().into_owned(), operation: operation() })??
}

pub async fn lift(machine: &Machine, owner: Uuid, is_over: impl Fn(&str) -> bool) -> Result<BTreeMap<String, NEBTreeSet<IpAddr>>, VolumeError> {
    let root = machine.root();
    let lifting = async {
        let Some(record) = Record::read(&root).await? else { return Ok(BTreeMap::new()) };
        let excluded = record.excluded_by(owner);
        if !excluded.keys().any(|client| is_over(client)) {
            return Ok(excluded);
        }
        let (record, files) = revised(&root, record, owner, |clients| clients.retain(|client, _| !is_over(client))).await?;
        root.place([record.exports()]).await?;
        Table::refresh(&root).await?.require_admitted(&record, |directory| directory.owner == owner)?;
        root.place(files).await?;
        root.place([record.file()?]).await?;
        Ok(record.excluded_by(owner))
    };
    root.while_locked(LOCK, lifting).await?
}

async fn revised(root: &Machine, record: Record, owner: Uuid, edit: impl Fn(&mut BTreeMap<String, NEBTreeSet<IpAddr>>)) -> Result<(Record, Vec<(PathBuf, Content)>), VolumeError> {
    let disks = record.exported_by(owner).map(|(_, directory)| directory.disk.clone()).collect::<BTreeSet<_>>();
    (!disks.is_empty()).ok_or(VolumeError::NotExported { owner })?;
    let attached = Disk::attached(root, &disks).await?;
    disks.iter().find(|disk| !attached.contains_key(*disk)).map_or(Ok(()), |disk| Err(record.detached(disk)))?;
    let revised = attached.into_iter().map(|(disk, records)| {
        let mut exclusions = records.exclusions.unwrap_or_default();
        edit(exclusions.entry(owner).or_default());
        (disk, exclusions)
    });
    let revised = revised.collect::<Vec<_>>();
    let files = revised.iter().map(|(disk, exclusions)| disk.exclude(exclusions)).collect::<Result<_, _>>()?;
    let revised = revised.into_iter().map(|(disk, exclusions)| (disk.filesystem, exclusions));
    Ok((Record { exclusions: iter::chain(record.exclusions, revised).collect(), ..record }, files))
}

async fn end_sessions(root: &Machine, clients: &NEBTreeSet<IpAddr>) -> Result<(), VolumeError> {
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
    let versions = root.text(["cat", "/proc/fs/nfsd/versions"]).await?.trim_ascii().to_owned();
    let has_sessions = versions.split_ascii_whitespace().contains(&"-4.0") && !versions.split_ascii_whitespace().any(|version| matches!(version, "+2" | "+3"));
    has_sessions.ok_or(VolumeError::Sessionless { versions })?;
    let sessions = Session::observe(root).await?;
    let folders = sessions.into_iter().filter(|(_, client, _)| clients.contains(client)).map(|(folder, ..)| folder).collect::<Vec<_>>();
    root.exec(shell(EXPIRE).args(folders)).await?;
    Ok(())
}
