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

use super::record::{Disk, Exclusion, Record};
use super::table::Table;
use super::{LOCK, SERVER, Session, service};
use crate::errors::ServerError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn exclude(machine: &Machine, owner: Uuid, client: &str, addresses: &NEBTreeSet<IpAddr>, within: Duration) -> Result<(), ServerError> {
    let root = machine.root();
    let excluding = async {
        let record = Record::read(&root).await?.ok_or(ServerError::NotExported { owner })?;
        let exclusion = Exclusion { owner, client: client.to_owned(), addresses: addresses.clone() };
        let (record, files) = revised(&root, record, owner, |former| former.client != client, Some(exclusion)).await?;
        root.place([record.file(&root)?]).await?;
        root.place(files).await?;
        root.place([record.exports()]).await?;
        Table::refresh(&root).await?.surplus(&record, None, |directory| directory.owner == owner).map_or(Ok(()), Err)?;
        end_sessions(&root, addresses).await
    };
    let outcome = timeout(within, root.while_locked(LOCK, excluding)).await;
    let operation = || format!("the exclusion of {}", addresses.iter().format(", "));
    outcome.map_err(|_| MachineError::Timeout { host: root.host().into_owned(), operation: operation() })??
}

pub async fn lift(machine: &Machine, owner: Uuid, is_over: impl Fn(&str) -> bool) -> Result<BTreeMap<String, NEBTreeSet<IpAddr>>, ServerError> {
    let root = machine.root();
    let lifting = async {
        let Some(record) = Record::read(&root).await? else { return Ok(BTreeMap::new()) };
        let excluded = record.excluded_by(owner);
        if !excluded.keys().any(|client| is_over(client)) {
            return Ok(excluded);
        }
        let (record, files) = revised(&root, record, owner, |former| !is_over(&former.client), None).await?;
        root.place([record.exports()]).await?;
        Table::refresh(&root).await?.missing(&record, |directory| directory.owner == owner).map_or(Ok(()), Err)?;
        root.place(files).await?;
        root.place([record.file(&root)?]).await?;
        Ok(record.excluded_by(owner))
    };
    root.while_locked(LOCK, lifting).await?
}

async fn revised(root: &Machine, record: Record, owner: Uuid, stays: impl Fn(&Exclusion) -> bool, added: Option<Exclusion>) -> Result<(Record, Vec<(PathBuf, Content)>), ServerError> {
    let disks = record.exported_by(owner).map(|(_, directory)| directory.disk.clone()).collect::<BTreeSet<_>>();
    (!disks.is_empty()).ok_or(ServerError::NotExported { owner })?;
    let attached = Disk::attached(root, &disks).await?;
    disks.iter().find(|disk| !attached.contains_key(*disk)).map_or(Ok(()), |disk| Err(record.detached(disk)))?;
    let revised = attached.into_iter().map(|(disk, records)| {
        let former = records.exclusions.into_iter().flatten().filter(|former| former.owner != owner || stays(former));
        (disk, former.chain(added.clone()).collect::<Vec<_>>())
    });
    let revised = revised.collect::<Vec<_>>();
    let files = revised.iter().map(|(disk, exclusions)| disk.exclude(root, exclusions)).collect::<Result<_, _>>()?;
    let revised = revised.into_iter().map(|(disk, exclusions)| (disk.filesystem, exclusions));
    Ok((Record { exclusions: iter::chain(record.exclusions, revised).collect(), ..record }, files))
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
