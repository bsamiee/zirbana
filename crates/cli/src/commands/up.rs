use core::fmt::{self, Write as _};
use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use futures::StreamExt as _;
use nonempty_collections::nev;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_catalog::{Member, machine, ports, secrets};
use zirbana_document::{Container, Document};
use zirbana_drivers::docker::{changed, daemon, observed};
use zirbana_drivers::postgres::read;
use zirbana_drivers::procedure::{ShareError, carried, planned};
use zirbana_executor::applied;
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Project, name, part, project, published};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::share::{Wanted, mover, worked};
use zirbana_resolver::{Instance, Keep, Resources, ShareKind, resolved, spelled};
use zirbana_store::{Holds, Part, Record, Replaced, StoreError, drawn, files, ported, shared, updated};
use zirbana_types::{Category, Generated, Name, Owner, Scope};

use super::apply::guested;
use super::emit::emitted;
use super::plan::{docker, steps};
use super::session::held;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

pub(crate) struct Started {
    pub(crate) session: Framed<UnixStream, LinesCodec>,
    pub(crate) parts: Vec<Name>,
    pub(crate) record: Record,
    pub(crate) replaced: BTreeSet<Replaced>,
}

struct Wanting {
    instance: Name,
    member: Member,
    volume: String,
    secrets: &'static [Generated],
    asked: Vec<(String, Holds)>,
}

pub(crate) async fn started(document: &Document, host: &Host, containers: &[Container<Keep>], instances: &[Instance], bound: NonZero<usize>) -> Result<Started, EngineError> {
    let backend = &document.backend;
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
    let (tell, told) = oneshot::channel();
    let engine = kept(Scope::User, &host.home.home, Own::Folder);
    let record = updated(&engine, backend, move |before| {
        let drawing = wanting.iter().map(|part| Part { instance: part.instance.clone(), volume: &part.volume, secrets: part.secrets }).collect::<Vec<_>>();
        let drawn = drawn(before, &drawing, &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
        let wanted = wanting.iter().flat_map(|part| ports(part.member).iter().map(|port| (&part.instance, *port)));
        let (ported, replaced) = ported(&drawn, wanted, &publishing)?;
        let after = wanting.iter().fold(ported, |record, part| {
            let asked = part.asked.iter().map(|(spelling, holds)| (spelling.as_str(), *holds));
            shared(&record, &part.instance, asked, UnwrapErr(SysRng))
        });
        match tell.send(replaced) {
            Ok(()) | Err(_) => Ok(after),
        }
    })
    .await?;
    let [_, lock] = files(&engine, backend);
    let replaced = told.await.map_err(|source| EngineError::Io { operation: Operation::Lock(lock), source: io::Error::other(source) })?;
    let record_of = |instance: &Name| record.instances.get(instance).ok_or_else(|| EngineError::Unkept { instance: instance.clone() });
    let daemon = daemon(&docker).await?;
    let machines = iter::zip(instances, &parts)
        .map(|(Instance { category, shares: _, placed: member }, instance)| {
            let kept = record_of(instance)?;
            let formed = machine(*category, *member, instance, &kept.secrets).ok_or_else(|| EngineError::Unkept { instance: instance.clone() })?;
            Ok::<_, EngineError>(part(&Project { name: &project(backend), session: &project(backend) }, instance, *member, formed, &kept.ports, containers, &daemon)?)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let steps = steps(&docker, &host.home.home, backend, containers, &machines, bound).await?;
    applied(async |change| Box::pin(changed(&docker, change)).await, bound, steps).await.map_err(EngineError::Docker)?;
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
                ShareKind::Database { extensions: _, structure: Some(structure), queues: _, streams: _, senders: _ } => read(&structure.folder).map(Some),
                ShareKind::Database { extensions: _, structure: None, queues: _, streams: _, senders: _ } | ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => Ok(None),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let works = instance.shares.iter().map(|share| work(&share.kind)).collect::<Vec<_>>();
        let wanted = iter::zip(&instance.shares, iter::zip(&spellings, iter::zip(&folders, &works))).map(|(share, (spelling, (folder, (rows, senders))))| {
            let extensions = match &share.kind {
                ShareKind::Database { extensions, structure: _, queues: _, streams: _, senders: _ } => extensions,
                ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => &none,
            };
            Wanted { owner: &share.owner, spelling, extensions, folder: folder.as_ref(), replicas: replicas(&share.owner), work: rows, senders }
        });
        let plan = planned(instance.placed, kept, &wanted.collect::<Vec<_>>()).await?;
        carried(kept, &plan).await?;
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
