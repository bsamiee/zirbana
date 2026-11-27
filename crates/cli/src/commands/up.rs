use core::fmt::{self, Write as _};
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::nev;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_catalog::{Member, machine, ports, secrets};
use zirbana_document::{Container, Document};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::{Docker, changed, daemon, observed};
use zirbana_drivers::share::postgres::read;
use zirbana_drivers::share::{carried, planned};
use zirbana_executor::applied;
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Project, Steps, name, part, project, published};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::share::{Wanted, mover, worked};
use zirbana_resolver::{Instance, Keep, Resources, ShareKind, resolved, spelled};
use zirbana_store::{Holds, Part, Record, Replaced, StoreError, drawn, files, ported, shared, updated};
use zirbana_types::{Category, Generated, Name, Owner, Scope};

use super::apply::{Here, guested};
use super::emit::emitted;
use super::plan::{docker, install, steps};
use super::session::held;
use super::tend::tended;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Started {
    pub(crate) session: Framed<UnixStream, LinesCodec>,
    pub(crate) parts: Vec<Name>,
    pub(crate) record: Record,
    pub(crate) replaced: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
}

#[derive(Clone)]
struct Wanting {
    instance: Name,
    member: Member,
    volume: String,
    secrets: &'static [Generated],
    asked: Vec<(String, Holds)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn redrawn(
    docker: &Docker,
    parts: &[Name],
    bound: NonZero<usize>,
    mut drawing: impl AsyncFnMut(&BTreeSet<NonZero<u16>>) -> Result<(Record, Steps), EngineError>,
) -> Result<Record, EngineError> {
    let mut refused = BTreeSet::new();
    loop {
        let (record, steps) = drawing(&refused).await?;
        let Err(failures) = applied(async |change| Box::pin(changed(docker, change)).await, bound, steps).await else { return Ok(record) };
        let loopbacks = parts.iter().filter_map(|instance| record.instances.get(instance)).flat_map(|stored| stored.ports.values().copied()).collect::<BTreeSet<_>>();
        let allocated = failures.iter().map(|failure| {
            let DriverError::Allocated { port, source: _ } = failure else { return None };
            loopbacks.contains(port).then_some(*port)
        });
        refused.extend(allocated.collect::<Option<Vec<_>>>().ok_or(failures)?);
    }
}

pub(crate) async fn started(document: &Document, host: &Host, containers: &[Container<Keep>], instances: &[Instance], bound: NonZero<usize>) -> Result<Started, EngineError> {
    let (backend, home) = (&document.backend, &host.home.home);
    let unshared = instances.iter().flat_map(|instance| &instance.shares).find_map(|share| matches!(share.kind, ShareKind::Project).then(|| share.owner.clone()));
    if let Some(owner) = unshared {
        return Err(EngineError::Unshared { owner, category: Category::Identity });
    }
    let work = |kind: &ShareKind| match kind {
        ShareKind::Database { extensions: _, structure: _, queues, streams, senders } => worked(queues, streams, senders),
        ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => (Vec::new(), Vec::new()),
    };
    let holding = |kind: &ShareKind| match kind {
        ShareKind::Database { extensions: _, structure: Some(_), queues: _, streams: _, senders: _ } => Holds::Migrated,
        ShareKind::Database { extensions: _, structure: None, queues: _, streams: _, senders: _ } | ShareKind::Prefix | ShareKind::Project => Holds::Login,
        ShareKind::Bucket => Holds::Key,
    };
    let wanting = instances
        .iter()
        .map(|Instance { category, shares, placed: member }| {
            let instance = Name::try_new(zirbana_catalog::instance(*category, *member)).map_err(|refusal| PlanError::Refused(nev![refusal]))?;
            let secrets = secrets(*category, *member).ok_or(DriverError::Unshared { member: *member })?;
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
    let parts = wanting.iter().map(|asking| asking.instance.clone()).collect::<Vec<_>>();
    let unkept = |instance: &Name| EngineError::Unkept { instance: instance.clone() };
    tended(home, bound).await;
    let (_guest, _restarted, _lock) = guested(document, host, true).await?;
    let docker = docker(host).await?;
    let (session, _) = held(home, &project(backend)).await?;
    let daemon = daemon(&docker).await?;
    let engine = kept(Scope::User, home, Own::Folder);
    let [_, lock] = files(&engine, backend);
    let mut replaced = BTreeMap::new();
    let record = redrawn(&docker, &parts, bound, async |refused: &BTreeSet<NonZero<u16>>| {
        let (running, _, _, volumes) = observed(&docker, backend, bound).await?;
        let (names, publishing) = (volumes.into_iter().map(|volume| volume.name).collect::<BTreeSet<_>>(), published(&running));
        let (drawing, refusing, (tell, told)) = (wanting.clone(), refused.clone(), oneshot::channel());
        let record = updated(&engine, backend, move |before| {
            let members = drawing.iter().map(|asking| Part { instance: asking.instance.clone(), volume: &asking.volume, secrets: asking.secrets }).collect::<Vec<_>>();
            let drawn = drawn(before, &members, &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
            let wanted = drawing.iter().flat_map(|asking| ports(asking.member).iter().map(|port| (&asking.instance, *port)));
            let (ported, moved) = ported(&drawn, wanted, &publishing, &refusing)?;
            let after = drawing.iter().fold(ported, |record, asking| {
                let asked = asking.asked.iter().map(|(spelling, holds)| (spelling.as_str(), *holds));
                shared(&record, &asking.instance, asked, UnwrapErr(SysRng))
            });
            match tell.send(moved) {
                Ok(()) | Err(_) => Ok(after),
            }
        })
        .await?;
        let moved = told.await.map_err(|source| EngineError::Io { operation: Operation::Lock(lock.clone()), source: io::Error::other(source) })?;
        for Replaced { instance, port, was } in moved {
            replaced.entry((instance, port)).or_insert(was);
        }
        let machines = iter::zip(instances, &parts)
            .map(|(Instance { category, shares: _, placed: member }, instance)| {
                let stored = record.instances.get(instance).ok_or_else(|| unkept(instance))?;
                let formed = machine(*category, *member, instance, &stored.secrets).ok_or_else(|| unkept(instance))?;
                Ok::<_, EngineError>(part(&Project { name: &project(backend), session: &project(backend) }, instance, *member, formed, &stored.ports, containers, &daemon)?)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((record, steps(&docker, host, backend, containers, &machines, bound).await?))
    })
    .await?;
    let none = BTreeSet::new();
    #[expect(clippy::expect_used, reason = "`clamp` holds each count within `u16`")]
    let replicas = |owner: &Owner| match owner {
        Owner::App { app, key: _ } => {
            let processes = document.apps.iter().find(|declared| declared.id == *app).map_or(0, |declared| declared.processes.len());
            u16::try_from(processes.clamp(1, usize::from(u16::MAX))).expect("a count clamped to `u16`")
        }
        Owner::Backend { name: _ } => 1,
    };
    for (stated, instance) in iter::zip(instances, &parts) {
        let stored = record.instances.get(instance).ok_or_else(|| unkept(instance))?;
        let spellings = stated.shares.iter().map(|share| spelled(&share.owner, stated.category)).collect::<Vec<_>>();
        let folders = stream::iter(&stated.shares)
            .map(async |share| match &share.kind {
                ShareKind::Database { extensions: _, structure: Some(structure), queues: _, streams: _, senders: _ } => read(&structure.folder).await.map(Some),
                ShareKind::Database { extensions: _, structure: None, queues: _, streams: _, senders: _ } | ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => Ok(None),
            })
            .buffered(bound.get())
            .try_collect::<Vec<_>>()
            .await?;
        let works = stated.shares.iter().map(|share| work(&share.kind)).collect::<Vec<_>>();
        let wanted = iter::zip(&stated.shares, iter::zip(&spellings, iter::zip(&folders, &works))).map(|(share, (spelling, (folder, (rows, senders))))| {
            let extensions = match &share.kind {
                ShareKind::Database { extensions, structure: _, queues: _, streams: _, senders: _ } => extensions,
                ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => &none,
            };
            Wanted { owner: &share.owner, spelling, extensions, folder: folder.as_ref(), replicas: replicas(&share.owner), work: rows, senders }
        });
        let plan = planned(stated.placed, instance, stored, &wanted.collect::<Vec<_>>()).await?;
        carried(instance, stored, &plan).await?;
    }
    Ok(Started { session, parts, record, replaced })
}

pub(crate) fn run(host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted()?;
    let Resources { containers, daemons: _, instances } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let bound = processors()?;
    let printed = |Started { session: _, parts, record, replaced }: &Started| -> Result<String, fmt::Error> {
        let mut text = String::new();
        for instance in parts {
            let addresses = record.instances.get(instance).into_iter().flat_map(|stored| &stored.ports).map(|(port, loopback)| format!("127.0.0.1:{loopback} for port {port}"));
            writeln!(text, "part {instance}: {}", addresses.collect::<Vec<_>>().join(", "))?;
        }
        for ((instance, port), was) in replaced {
            match record.instances.get(instance).and_then(|stored| stored.ports.get(port)) {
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
        let installing = install(host).await?;
        zirbana_executor::carried(&Here { host, sizes: document.local.docker, docker: None }, bound, installing, Steps::default(), &[]).await?;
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
