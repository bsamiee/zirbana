use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt as _, stream};
use itertools::Itertools as _;
use nonempty_collections::{NEVec, nev};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_catalog::{machine, ports, secrets};
use zirbana_document::{Container, Document, processes};
use zirbana_drivers::docker::{Docker, changed, observed};
use zirbana_drivers::share::postgres::read;
use zirbana_drivers::share::{carried, planned};
use zirbana_drivers::{DriverError, locked};
use zirbana_executor::{Drivers as _, applied};
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Project, Steps, endpoint, name, part, project, published};
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_planner::share::{Row, Wanted, mover, senders, worked};
use zirbana_resolver::{Instance, Keep, Resources, ShareKind, resolved, spelled};
use zirbana_store::{Holds, Part, Record, Replaced, StoreError, drawn, ported, shared, updated};
use zirbana_types::{Generated, Name, Owner, Scope};

use super::apply::{Here, guested};
use super::emit::emitted;
use super::session::held;
use super::tend::tended;
use crate::error::{EngineError, Operation};
use crate::host::{Host, SYSTEM, printed, processors, runtime};
use crate::local::{agent, docker, install, steps};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Started {
    pub(crate) session: Framed<UnixStream, LinesCodec>,
    pub(crate) parts: Vec<Name>,
    pub(crate) record: Record,
    pub(crate) replaced: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
}

struct Asked<'resolved> {
    owner: &'resolved Owner,
    spelling: String,
    work: Vec<Row>,
    holds: Holds,
    extensions: &'resolved BTreeSet<String>,
    folder: Option<&'resolved Path>,
}

struct Wanting {
    instance: Name,
    ports: &'static [NonZero<u16>],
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
    let (backend, home, project, none) = (&document.backend, &host.home.home, project(&document.backend), BTreeSet::new());
    let unkept = |instance: &Name| EngineError::Unkept { instance: instance.clone() };
    let asks = instances.iter().map(|instance| {
        let asked = instance.shares.iter().map(|share| {
            let (work, holds, extensions, folder) = match &share.kind {
                ShareKind::Database { extensions, structure: Some(structure), queues, streams } => (worked(queues, streams), Holds::Migrated, extensions, Some(structure.folder.as_path())),
                ShareKind::Database { extensions, structure: None, queues, streams } => (worked(queues, streams), Holds::Login, extensions, None),
                ShareKind::Bucket => (Vec::new(), Holds::Key, &none, None),
                ShareKind::Prefix | ShareKind::Project => (Vec::new(), Holds::Login, &none, None),
            };
            Asked { owner: &share.owner, spelling: spelled(&share.owner, instance.category), work, holds, extensions, folder }
        });
        asked.collect::<Vec<_>>()
    });
    let asks = asks.collect::<Vec<_>>();
    let wanting = iter::zip(instances, &asks).map(|(Instance { category, shares, placed: member }, asked)| {
        if let Some(share) = shares.iter().find(|share| matches!(share.kind, ShareKind::Project)) {
            return Err(EngineError::Unshared { owner: share.owner.clone(), category: *category });
        }
        let instance = Name::try_new(zirbana_catalog::instance(*category, *member)).map_err(|refusal| PlanError::Refused(nev![refusal]))?;
        let secrets = secrets(*category, *member).ok_or(DriverError::Unshared { member: *member })?;
        let logins = asked.iter().flat_map(|Asked { owner: _, spelling, work, holds, extensions: _, folder: _ }| {
            let roles = iter::chain((!work.is_empty()).then(|| mover(spelling)), senders(work).into_iter().map(str::to_owned));
            iter::chain([(spelling.clone(), *holds)], roles.map(|role| (role, Holds::Login)))
        });
        let volume = name(&project, &instance);
        Ok(Wanting { instance, ports: ports(*member), volume, secrets, asked: logins.collect() })
    });
    let wanting = wanting.collect::<Result<Arc<[_]>, EngineError>>()?;
    let parts = wanting.iter().map(|asking| asking.instance.clone()).collect::<Vec<_>>();
    let needs = !containers.is_empty() || !instances.is_empty();
    tended(home, bound).await;
    let (_guest, _restarted, guarding) = guested(document, host, needs).await?;
    drop(guarding);
    let here = Here { host, sizes: document.local.docker, docker: None };
    for change in &agent(host, document).await? {
        here.supervised(change).await?;
    }
    let (session, _) = held(home, &project).await?;
    if !needs {
        return Ok(Started { session, parts, record: Record::default(), replaced: BTreeMap::new() });
    }
    let (docker, daemon) = docker(host).await?.ok_or_else(|| DriverError::Stopped { socket: endpoint(SYSTEM, home) })?;
    let _holding = locked(kept(Scope::User, home, Own::ProjectLock { project: &project })).await?;
    let (engine, named) = (kept(Scope::User, home, Own::In(Subfolder::Store)), Project { name: &project, session: &project });
    let mut replaced = BTreeMap::new();
    let record = redrawn(&docker, &parts, bound, async |refused: &BTreeSet<NonZero<u16>>| {
        let observed = observed(&docker, backend, bound).await?;
        let (running, _, _, volumes) = &observed;
        let (claimed, publishing) = (volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(running));
        let (drawing, refusing, (tell, mut told)) = (Arc::clone(&wanting), refused.clone(), oneshot::channel());
        let record = updated(&engine, backend, move |before| {
            let members = drawing.iter().map(|asking| Part { instance: asking.instance.clone(), volume: &asking.volume, secrets: asking.secrets });
            let drawn = drawn(before, &members.collect::<Vec<_>>(), &claimed, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
            let wanted = drawing.iter().flat_map(|asking| asking.ports.iter().map(|port| (&asking.instance, *port)));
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
        #[expect(clippy::expect_used, reason = "`updated` returns a record once its change sent the moved ports")]
        let moved = told.try_recv().expect("the moved ports of a change that ran");
        for Replaced { instance, port, was } in moved {
            replaced.entry((instance, port)).or_insert(was);
        }
        let machines = iter::zip(instances, &*wanting).map(|(stated, asking)| {
            let stored = record.instances.get(&asking.instance).ok_or_else(|| unkept(&asking.instance))?;
            let formed = machine(stated.category, stated.placed, &asking.instance, &stored.secrets).ok_or_else(|| unkept(&asking.instance))?;
            Ok::<_, EngineError>(part(&named, &asking.instance, stated.placed, formed, &stored.ports, containers, &daemon)?)
        });
        let machines = machines.collect::<Result<Vec<_>, _>>()?;
        Ok((record, steps(host, backend, containers, &machines, &observed, daemon.gateway, bound).await?))
    })
    .await?;
    let counts = document.apps.iter().map(|app| (&app.id, processes(app).count().min(usize::from(u16::MAX)))).collect::<BTreeMap<_, _>>();
    #[expect(clippy::expect_used, reason = "`min` holds each count within `u16`")]
    let replicas = |owner: &Owner| match owner {
        Owner::App { app, key: _ } => counts.get(app).map_or(0, |count| u16::try_from(*count).expect("a count within `u16`")),
        Owner::Backend { name: _ } => 1,
    };
    let stores = parts.iter().map(|instance| record.instances.get(instance).ok_or_else(|| unkept(instance))).collect::<Result<Vec<_>, _>>()?;
    let outcomes = stream::iter(iter::zip(instances, iter::zip(&asks, iter::zip(&parts, stores))))
        .map(async |(stated, (asked, (instance, stored)))| -> Result<(), NEVec<DriverError>> {
            let reading = stream::iter(asked).map(async |asking| OptionFuture::from(asking.folder.map(read)).await.transpose());
            let (folders, unread): (Vec<_>, Vec<_>) = reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
            NEVec::try_from_vec(unread).map_or(Ok(()), Err)?;
            let wanted = iter::zip(asked, &folders).map(|(asking, folder)| Wanted {
                owner: asking.owner,
                spelling: &asking.spelling,
                extensions: asking.extensions,
                folder: folder.as_ref(),
                replicas: replicas(asking.owner),
                work: &asking.work,
            });
            let plan = planned(stated.placed, instance, stored, &wanted.collect::<Vec<_>>()).await?;
            carried(instance, stored, &plan).await
        })
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let failed = outcomes.into_iter().filter_map(Result::err).flatten().collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
    Ok(Started { session, parts, record, replaced })
}

pub(crate) fn run(host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted(&host.home.home)?;
    let Resources { containers, daemons: _, instances } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(None, refusals))?;
    let bound = processors()?;
    let printing = |Started { session: _, parts, record, replaced }: &Started| -> Result<String, EngineError> {
        let unkept = |instance: &Name| EngineError::Unkept { instance: instance.clone() };
        let stored = |instance: &Name| record.instances.get(instance).map(|found| &found.ports).ok_or_else(|| unkept(instance));
        let ported = parts.iter().map(|instance| Ok((instance, stored(instance)?))).collect::<Result<Vec<_>, EngineError>>()?;
        let current = |instance: &Name, port: &NonZero<u16>| stored(instance)?.get(port).ok_or_else(|| unkept(instance));
        let moved = replaced.iter().map(|((instance, port), was)| Ok((instance, port, was, current(instance, port)?)));
        let moved = moved.collect::<Result<Vec<_>, EngineError>>()?;
        let listed = ported.iter().format_with("", |(instance, ports), line| {
            let entries = ports.iter().format_with(", ", |(port, loopback), entry| entry(&format_args!("127.0.0.1:{loopback} for port {port}")));
            line(&format_args!("part {instance}: {entries}\n"))
        });
        let shifted = moved.iter().format_with("", |(instance, port, was, now), line| line(&format_args!("port {port} of part {instance} moved from {was}, which another process holds, to {now}\n")));
        let filed = written.files.iter().format_with("", |file, line| line(&format_args!("file {}\n", file.display())));
        Ok(format!("{listed}{shifted}{filed}"))
    };
    runtime()?.block_on(async {
        let listened = |kind| signal(kind).map_err(|source| EngineError::Io { operation: Operation::Signal, source });
        let (mut interrupted, mut terminated) = (listened(SignalKind::interrupt())?, listened(SignalKind::terminate())?);
        let holding = async {
            let installing = install(host, &[]).await?;
            zirbana_executor::carried(&Here { host, sizes: document.local.docker, docker: None }, bound, installing, Steps::default(), &[]).await?;
            let mut started = started(&document, host, &containers, &instances, bound).await?;
            printed("the parts", printing(&started)?.as_bytes())?;
            Err::<(), _>(match started.session.next().await {
                Some(Err(failure)) => EngineError::from(failure),
                Some(Ok(_)) | None => EngineError::Closed,
            })
        };
        tokio::select! {
            ended = holding => ended,
            Some(()) = interrupted.recv() => Ok(()),
            Some(()) = terminated.recv() => Ok(()),
        }
    })
}
