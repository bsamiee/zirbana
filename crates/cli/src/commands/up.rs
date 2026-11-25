//! `zirbana up`: the parts the apps of this directory's definition need, started on this computer under the session label `<backend>.local`
//! with their shares made, printed with their loopback ports and each app's file, and held until `INT` or `TERM` (decisions 288, 332, 361, 362,
//! and 474).
//!
//! The parts' start is the one `exec` shares, so an `exec` beside an `up` joins the parts it holds (decision 336): the guest on a Mac, the hold of
//! the session label before any part is created, each part's secrets, loopback ports, and shares drawn and kept under the store's lock, the parts
//! planned beside the declared containers of `local`, which the plan would otherwise remove as no row's, carried out by the executor, and each
//! instance's shares made through the share procedure of its member (decisions 455 to 463).

use core::fmt::{self, Write as _};
use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use futures::StreamExt as _;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_catalog::{Category, Member, machine, ports, secrets};
use zirbana_document::{Container, Document};
use zirbana_drivers::docker::{changed, daemon, observed};
use zirbana_drivers::postgres::read;
use zirbana_drivers::procedure::{ShareError, carried, planned};
use zirbana_executor::applied;
use zirbana_planner::docker::{PartError, Project, image, name, part, project, published};
use zirbana_planner::share::{Wanted, mover, worked};
use zirbana_resolver::{Instance, Keep, Resources, ShareKind, resolved, spelled};
use zirbana_store::{Asked, Holds, Part, Record, Replaced, StoreError, drawn, ported, shared, updated};
use zirbana_types::{Generated, Name, Owner};

use super::apply::guested;
use super::emit::emitted;
use super::plan::{docker, folder, steps};
use super::session::held;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

/// What starting a backend's parts leaves: the connection that holds `<backend>.local`, whose close ends them 10 seconds later (decision 362),
/// the name of each part's instance, the record the store keeps of them, and each loopback port it replaced (decision 332).
pub(crate) struct Started {
    pub(crate) session: Framed<UnixStream, LinesCodec>,
    pub(crate) parts: Vec<Name>,
    pub(crate) record: Record,
    pub(crate) replaced: BTreeSet<Replaced>,
}

/// One part as the store's blocking task takes it, owned: its instance, its member, the volume its server keeps data in, the secrets its
/// containers read, and each share asked of it by its spelling.
struct Wanting {
    instance: Name,
    member: Member,
    volume: String,
    secrets: &'static [Generated],
    asked: Vec<(String, Holds)>,
}

/// Starts the parts `local` runs for `instances` on this computer's Docker beside its declared `containers`, at most `bound` changes at once,
/// and makes their shares, once the session process holds `<backend>.local` for this command.
///
/// Each part's secrets, loopback ports, and shares are drawn and kept under the store's lock, a kept port another process holds replaced
/// (decisions 332, 360, 455, 456, 459, and 463), a database holding the work schema asking its mover's login and each sender's beside its own
/// (decision 283), and each share is made through its member's share procedure once its part is ready, its work schema's rows among it (decisions
/// 461, 559, and 560).
pub(crate) async fn started(document: &Document, host: &Host, containers: &[Container<Keep>], instances: &[Instance], bound: NonZero<usize>) -> Result<Started, EngineError> {
    let backend = &document.backend;
    // A project of the directory, which no share procedure makes yet, refuses the command before it changes anything.
    let unshared = instances.iter().flat_map(|instance| &instance.shares).find_map(|share| matches!(share.kind, ShareKind::Project).then(|| share.owner.clone()));
    if let Some(owner) = unshared {
        return Err(EngineError::Unshared { owner, category: Category::Identity });
    }
    // The rows and senders' roles of each share, the work schema's where it is a database (decisions 283 and 560).
    let work = |kind: &ShareKind| match kind {
        ShareKind::Database { extensions: _, structure: _, work, senders } => worked(work, senders),
        ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => (Vec::new(), Vec::new()),
    };
    let holding = |kind: &ShareKind| match kind {
        ShareKind::Database { extensions: _, structure: Some(_), work: _, senders: _ } => Holds::Migrated,
        ShareKind::Database { extensions: _, structure: None, work: _, senders: _ } | ShareKind::Prefix | ShareKind::Project => Holds::Login,
        ShareKind::Bucket => Holds::Key,
    };
    let wanting = instances
        .iter()
        .map(|Instance { category, shares, placed: member }| {
            let instance = Name::try_new(zirbana_catalog::instance(*category, *member)).map_err(|refusal| PartError::Refused(NEVec::new(refusal)))?;
            let secrets = secrets(*category, *member).ok_or(ShareError::Unshared { member: *member })?;
            let asked = shares.iter().flat_map(|share| {
                let (spelling, (rows, senders)) = (spelled(&share.owner, *category), work(&share.kind));
                let logins = iter::chain((!rows.is_empty()).then(|| mover(&spelling)), senders).map(|role| (role, Holds::Login));
                iter::once((spelling, holding(&share.kind))).chain(logins).collect::<Vec<_>>()
            });
            let asked = asked.collect();
            let volume = name(&project(backend), &instance);
            Ok::<_, EngineError>(Wanting { instance, member: *member, volume, secrets, asked })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let parts = wanting.iter().map(|part| part.instance.clone()).collect::<Vec<_>>();
    let (_guest, _restarted, _lock) = guested(document, host, true).await?;
    let docker = docker(host).await?;
    let (session, _) = held(&host.home.home, &project(backend)).await?;
    let (observed, _, _, volumes) = observed(&docker, backend).await?;
    let (names, publishing) = (volumes.into_iter().map(|volume| volume.name).collect::<BTreeSet<_>>(), published(&observed));
    // The ports the draw replaced, which the record keeps no trace of, leave the store's task beside it.
    let (tell, told) = oneshot::channel();
    let record = updated(&folder(host), backend, move |before| {
        let drawing = wanting.iter().map(|part| Part { instance: part.instance.clone(), volume: &part.volume, secrets: part.secrets }).collect::<Vec<_>>();
        let drawn = drawn(before, &drawing, &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
        let wanted = wanting.iter().flat_map(|part| ports(part.member).iter().map(|port| (&part.instance, port.get())));
        let (ported, replaced) = ported(&drawn, wanted, &publishing)?;
        let after = wanting.iter().fold(ported, |record, part| {
            let asked = part.asked.iter().map(|(spelling, holds)| Asked { spelling, holds: *holds }).collect::<Vec<_>>();
            shared(&record, &part.instance, &asked, UnwrapErr(SysRng))
        });
        // A receiver that went holds no command to tell.
        match tell.send(replaced) {
            Ok(()) | Err(_) => Ok(after),
        }
    })
    .await?;
    // The task sends what it replaced before it returns the record it wrote, so a record comes with its replaced ports.
    let replaced = told.await.map_err(|source| EngineError::Io { operation: Operation::Lock("store"), source: io::Error::other(source) })?;
    let record_of = |instance: &Name| record.instances.get(instance).ok_or_else(|| EngineError::Unkept { instance: instance.clone() });
    let daemon = daemon(&docker).await?;
    let machines = iter::zip(instances, &parts)
        .map(|(Instance { category, shares: _, placed: member }, instance)| {
            let kept = record_of(instance)?;
            let formed = machine(*category, *member, instance, &kept.secrets).ok_or_else(|| EngineError::Unkept { instance: instance.clone() })?;
            Ok::<_, EngineError>(part(&Project { name: &project(backend), session: &project(backend) }, instance, &image(*member, &daemon)?, formed, &kept.ports, containers, SYSTEM)?)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let steps = steps(&docker, backend, containers, &machines, bound).await?;
    applied(async |change| Box::pin(changed(&docker, change)).await, bound, steps).await.map_err(EngineError::Docker)?;
    // The copies of the processes that reach a share: one of each of its app's processes, since a process's copies are a place row's of a named
    // environment (decision 623), and one where the app states no process, which `exec` runs as one (decision 306).
    let replicas = |owner: &Owner| match owner {
        Owner::App { app, key: _ } => {
            let processes = document.apps.iter().filter(|held| held.id == *app).flat_map(|held| held.processes.values());
            processes.fold(0_u16, |copies, _| copies.saturating_add(1)).max(1)
        }
        Owner::Backend { name: _ } => 1,
    };
    let none = BTreeSet::new();
    for (instance, name) in iter::zip(instances, &parts) {
        let kept = record_of(name)?;
        let spellings = instance.shares.iter().map(|share| spelled(&share.owner, instance.category)).collect::<Vec<_>>();
        let folders = instance
            .shares
            .iter()
            .map(|share| match &share.kind {
                ShareKind::Database { extensions: _, structure: Some(structure), work: _, senders: _ } => read(&structure.folder).map(Some),
                ShareKind::Database { extensions: _, structure: None, work: _, senders: _ } | ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => Ok(None),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let works = instance.shares.iter().map(|share| work(&share.kind)).collect::<Vec<_>>();
        let wanted = iter::zip(&instance.shares, iter::zip(&spellings, iter::zip(&folders, &works))).map(|(share, (spelling, (folder, (rows, senders))))| {
            let extensions = match &share.kind {
                ShareKind::Database { extensions, structure: _, work: _, senders: _ } => extensions,
                ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => &none,
            };
            Wanted { owner: &share.owner, spelling, extensions, folder: folder.as_ref(), replicas: replicas(&share.owner), work: rows, senders }
        });
        let plan = planned(instance.placed, kept, &wanted.collect::<Vec<_>>()).await?;
        carried(kept, &plan).await?;
    }
    Ok(Started { session, parts, record, replaced })
}

/// Starts the parts the apps need, prints each part with each loopback port it publishes and the container port behind it, each port the store
/// replaced, and each app's file (decision 474), and holds them until `INT` or `TERM` reaches this process, or the session process ends its hold.
pub(crate) fn run(host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted()?;
    let Resources { containers, daemons: _, instances } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let bound = processors()?;
    let printed = |Started { session: _, parts, record, replaced }: &Started| -> Result<String, fmt::Error> {
        let mut text = String::new();
        for instance in parts {
            let published = record.instances.get(instance).into_iter().flat_map(|kept| &kept.ports).map(|(port, loopback)| format!("127.0.0.1:{loopback} for port {port}"));
            writeln!(text, "part {instance}: {}", published.collect::<Vec<_>>().join(", "))?;
        }
        for Replaced { instance, port, was } in replaced {
            match record.instances.get(instance).and_then(|kept| kept.ports.get(port)) {
                Some(now) => writeln!(text, "port {port} of part {instance} moved from {was}, which another process holds, to {now}")?,
                None => writeln!(text, "port {port} of part {instance} moved from {was}, which another process holds")?,
            }
        }
        for file in &written.files {
            writeln!(text, "file {}", file.display())?;
        }
        Ok(text)
    };
    runtime()?.block_on(async {
        let listening = |source| EngineError::Io { operation: Operation::Signal, source };
        let (mut interrupted, mut terminated) = (signal(SignalKind::interrupt()).map_err(listening)?, signal(SignalKind::terminate()).map_err(listening)?);
        let mut started = started(&document, host, &containers, &instances, bound).await?;
        let text = printed(&started).map_err(|source| EngineError::Io { operation: Operation::Print("the parts"), source: io::Error::other(source) })?;
        crate::printed("the parts", text.as_bytes())?;
        tokio::select! {
            Some(()) = interrupted.recv() => Ok(()),
            Some(()) = terminated.recv() => Ok(()),
            Some(_) | None = started.session.next() => Err(EngineError::Closed),
        }
    })
}
