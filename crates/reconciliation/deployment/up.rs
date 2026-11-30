use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt as _, stream};
use itertools::Itertools as _;
use nonempty_collections::{NEVec, nev};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::net::UnixStream;
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_docker::{Docker, DockerError, Formed, ProjectObservation, Steps, changed, endpoint, name, observe_project, project, published};
use zirbana_document::postgres::Extension;
use zirbana_document::{Category, Container, Document, LOCAL, Label, MachineForm, Member, Name, Routing, SYSTEM, ServiceMode, form, instance, interface, literal, ports};
use zirbana_image::{Image, acquire, select_acquisitions};
use zirbana_plan::{EngineHome, Front, Instance, InstancePort, Keep, Own, Resources, Share, ShareKind, Subfolder, kept, resolved};
use zirbana_planner::PlannerError;
use zirbana_shares::postgres::{Row, read, roles, worked};
use zirbana_shares::{Procedure, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Record, Replaced, StateError, assign_ports, draw_credentials, draw_secrets, update};

use crate::apply::{Here, guested};
use crate::host::{Host, Run, locked, printed, processors};
use crate::housekeeping::tended;
use crate::plan::{agent, docker, steps};
use crate::session::held;
use crate::shares::{apply_shares, plan_shares};
use crate::walk::{Drivers as _, applied};
use crate::{DeploymentError, DriverError, Exchange, Printed};

// --- [MODELS] --------------------------------------------------------------------------

struct Asked<'resolved> {
    share: &'resolved Share,
    work: Vec<Row>,
    holds: CredentialKind,
    extensions: &'resolved BTreeSet<Extension>,
    folder: Option<&'resolved Path>,
}

struct Wanting {
    instance: Name,
    category: Category,
    member: Member,
    ports: &'static [NonZero<u16>],
    volume: String,
    form: MachineForm,
    procedure: Procedure,
    asked: Vec<(String, CredentialKind)>,
}

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Started {
    pub(crate) session: Framed<UnixStream, LinesCodec>,
    pub(crate) parts: Vec<Name>,
    pub(crate) record: Record,
    pub(crate) replaced: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn redrawn(
    docker: &Docker,
    parts: &[Name],
    bound: NonZero<usize>,
    mut drawing: impl AsyncFnMut(&BTreeSet<NonZero<u16>>) -> Result<(Record, Vec<Image>, Steps), DeploymentError>,
) -> Result<Record, DeploymentError> {
    let mut refused = BTreeSet::new();
    loop {
        let (record, acquisitions, steps) = drawing(&refused).await?;
        let outcome = applied::<_, _, DriverError>(async |image| acquire(docker, &image).await, async |change| Box::pin(changed(docker, change)).await, bound, acquisitions, steps).await;
        let Err(failures) = outcome else { return Ok(record) };
        let loopbacks = parts.iter().filter_map(|instance| record.instances.get(instance)).flat_map(|stored| stored.ports.values().copied()).collect::<BTreeSet<_>>();
        let allocated = failures.iter().map(|failure| {
            let DriverError::Docker(DockerError::Allocated { port, source: _ }) = failure else { return None };
            loopbacks.contains(port).then_some(*port)
        });
        refused.extend(allocated.collect::<Option<Vec<_>>>().ok_or(failures)?);
    }
}

pub(crate) async fn started(document: &Document, host: &Host, containers: &[Container<Keep>], instances: &[Instance], bound: NonZero<usize>) -> Result<Started, DeploymentError> {
    let (backend, home, project, none) = (&document.backend, &host.home, project(&document.backend, &literal!(Name, LOCAL)), BTreeSet::new());
    #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
    let label = Label::try_new(project.to_string()).expect("a project's text");
    let unrecorded = |instance: &Name| DeploymentError::from(PlannerError::Plan(zirbana_plan::PlanError::Unrecorded { instance: instance.clone() }));
    let asks = instances.iter().map(|instance| {
        let asked = instance.shares.iter().map(|share| {
            let (work, holds, extensions, folder) = match &share.kind {
                ShareKind::Database { extensions, structure: Some(structure), queues, streams } => (worked(queues, streams), CredentialKind::Migrated, extensions, Some(structure.folder.as_path())),
                ShareKind::Database { extensions, structure: None, queues, streams } => (worked(queues, streams), CredentialKind::Login, extensions, None),
                ShareKind::Bucket { lock: _ } => (Vec::new(), CredentialKind::Key, &none, None),
                ShareKind::Prefix | ShareKind::Project => (Vec::new(), CredentialKind::Login, &none, None),
            };
            Asked { share, work, holds, extensions, folder }
        });
        asked.collect::<Vec<_>>()
    });
    let asks = asks.collect::<Vec<_>>();
    let fronted = instances.iter().filter(|stated| matches!(interface(stated.category).routing, Routing::Proxied));
    let unlocked = fronted.flat_map(|stated| stated.shares.iter().map(|share| (instance(stated.category), share)));
    let unlocked = unlocked.filter(|(_, share)| matches!(share.kind, ShareKind::Bucket { lock: false }));
    let unlocked = unlocked.map(|(of, share)| (of, share.spelling.clone())).collect::<Vec<_>>();
    let wanting = iter::zip(instances, &asks).map(|(Instance { category, shares, placed: member }, asked)| {
        if let Some(share) = shares.iter().find(|share| matches!(share.kind, ShareKind::Project)) {
            return Err(DeploymentError::Unshared { owner: share.owner.clone(), category: *category });
        }
        let (instance, form) = (instance(*category), form(*category, *member).ok_or(DeploymentError::Formless { category: *category, member: *member })?);
        let owned = asked.iter().map(|ask| (ask.share.spelling.clone(), ask.holds));
        let moving = asked.iter().flat_map(|ask| roles(&ask.share.spelling, &ask.work).map(|role| (role, CredentialKind::Login)));
        let procedure = match member {
            Member::Traefik => Procedure::Traefik { unlocked: unlocked.clone() },
            Member::Postgres | Member::Valkey | Member::Seaweedfs | Member::Rustfs | Member::Zitadel => Procedure::try_from(*member)?,
        };
        let (volume, logins) = (name(&project, &instance), iter::chain(owned, moving).collect());
        Ok(Wanting { instance, category: *category, member: *member, ports: ports(*member), volume, form, procedure, asked: logins })
    });
    let wanting = wanting.collect::<Result<Arc<[_]>, DeploymentError>>()?;
    let parts = wanting.iter().map(|asking| asking.instance.clone()).collect::<Vec<_>>();
    let needs = !containers.is_empty() || !instances.is_empty();
    tended(home, bound).await;
    guested(document, host, needs).await?;
    let here = Here { host, sizes: document.local.docker };
    for change in agent(host, document.local.docker.start).await?.iter().flatten() {
        here.supervised(change).await?;
    }
    let (session, _) = held(home, &label).await?;
    if !needs {
        return Ok(Started { session, parts, record: Record::default(), replaced: BTreeMap::new() });
    }
    let (docker, daemon) = docker(host).await?.ok_or_else(|| DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(home)) })?;
    let _holding = locked(kept(EngineHome::User(home), Own::ProjectLock { project: label.as_ref() }), fs_err::File::lock).await?;
    let engine = kept(EngineHome::User(home), Own::In(Subfolder::Store));
    let mut replaced = BTreeMap::new();
    let record = redrawn(&docker, &parts, bound, async |refused: &BTreeSet<NonZero<u16>>| {
        let observed = observe_project(&docker, &project, bound).await?;
        let ProjectObservation { containers: running, networks: _, listed: _, volumes } = &observed;
        let (claimed, publishing) = (volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(running));
        let (wants, refusing) = (Arc::clone(&wanting), refused.clone());
        let (record, moved) = update(&engine, backend, move |before| {
            let members = wants.iter().map(|held| {
                let volume = held.form.volume().map(|_| held.volume.as_str());
                CredentialRequest { instance: held.instance.clone(), volume, secrets: held.form.secrets() }
            });
            let drawn = draw_secrets(before, &members.collect::<Vec<_>>(), &claimed, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
            let wanted = wants.iter().flat_map(|asking| asking.ports.iter().map(|port| (&asking.instance, *port)));
            let (ported, moved) = assign_ports(&drawn, wanted, &publishing, &refusing)?;
            let asked = wants.iter().map(|asking| (&asking.instance, asking.asked.iter().map(|(spelling, holds)| (spelling.as_str(), *holds))));
            Ok((asked.fold(ported, |record, (instance, logins)| draw_credentials(&record, instance, logins, UnwrapErr(SysRng))), moved))
        })
        .await?;
        for Replaced { instance, port, was } in moved {
            replaced.entry((instance, port)).or_insert(was);
        }
        let formed = wanting.iter().map(|asking| {
            let stored = record.instances.get(&asking.instance).ok_or_else(|| unrecorded(&asking.instance))?;
            let services = asking.form.services(&asking.instance, ServiceMode::Deployed, &stored.secrets);
            let services = services.map_err(|secrets| DeploymentError::Undrawn { instance: asking.instance.clone(), secrets })?;
            let image = Image::resolve(asking.member, &daemon)?;
            let (instance, category, member) = (asking.instance.clone(), asking.category, asking.member);
            Ok::<_, DeploymentError>((Formed { instance, image: image.selector(), category, member, services, ports: &stored.ports }, image))
        });
        let (formed, members): (Vec<_>, Vec<_>) = formed.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        let fronts = zirbana_docker::fronts(&formed);
        let fronting = fronts.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>();
        let (flags, upload) = zirbana_shares::traefik::fronted(&fronting)?;
        let machines = zirbana_docker::parts(&project, formed, containers, &daemon, &flags, &upload)?;
        let (pulled, stepped) = steps(host, &project, containers, &machines, &observed, daemon.gateway, bound).await?;
        Ok((record, select_acquisitions(&stepped, pulled.iter().chain(&members)), stepped))
    })
    .await?;
    let stores = parts.iter().map(|instance| record.instances.get(instance).ok_or_else(|| unrecorded(instance))).collect::<Result<Vec<_>, _>>()?;
    let outcomes = stream::iter(iter::zip(&*wanting, iter::zip(&asks, stores)))
        .map(async |(asking, (asked, stored))| -> Result<(), NEVec<DriverError>> {
            let reading = stream::iter(asked).map(async |ask| OptionFuture::from(ask.folder.map(read)).await.transpose());
            let (folders, unread): (Vec<_>, Vec<_>) = reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
            NEVec::try_from_vec(unread.into_iter().map(DriverError::from).collect()).map_or(Ok(()), Err)?;
            let wanted = iter::zip(asked, &folders).map(|(ask, folder)| Wanted {
                owner: &ask.share.owner,
                spelling: &ask.share.spelling,
                extensions: ask.extensions,
                folder: folder.as_ref(),
                replicas: ask.share.replicas,
                work: &ask.work,
                lock: matches!(ask.share.kind, ShareKind::Bucket { lock: true }),
            });
            let plan = plan_shares(&asking.procedure, &docker, &project, &asking.instance, stored, &wanted.collect::<Vec<_>>(), bound).await?;
            apply_shares(&docker, &project, &asking.instance, stored, &plan).await
        })
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let failed = outcomes.into_iter().filter_map(Result::err).flatten().collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
    Ok(Started { session, parts, record, replaced })
}

pub async fn up(run: &mut Run, document: &Document, files: &[PathBuf], host: &Host) -> Result<(), DeploymentError> {
    {
        let Resources { containers, daemons: _, instances } = resolved(document, SYSTEM).map_err(|refusals| DeploymentError::Refused { refusals, environment: None })?;
        let bound = processors()?;
        let printing = |Started { session: _, parts, record, replaced }: &Started| -> Result<String, DeploymentError> {
            let (address, unrecorded) = (Ipv4Addr::LOCALHOST, |instance: &Name| DeploymentError::from(PlannerError::Plan(zirbana_plan::PlanError::Unrecorded { instance: instance.clone() })));
            let stored = |instance: &Name| record.instances.get(instance).map(|found| &found.ports).ok_or_else(|| unrecorded(instance));
            let ported = parts.iter().map(|instance| Ok((instance, stored(instance)?)));
            let ported = ported.filter_ok(|(_, ports)| !ports.is_empty()).collect::<Result<Vec<_>, DeploymentError>>()?;
            let current = |of, port: NonZero<u16>| {
                stored(of)?.get(&port).ok_or_else(|| DeploymentError::from(PlannerError::Plan(zirbana_plan::PlanError::Unported { ports: nev![InstancePort { instance: of.clone(), port }] })))
            };
            let moved = replaced.iter().map(|((instance, port), was)| Ok((instance, port, was, current(instance, *port)?)));
            let moved = moved.collect::<Result<Vec<_>, DeploymentError>>()?;
            let listed = ported.iter().format_with("", |(instance, ports), line| {
                let entries = ports.iter().format_with(", ", |(port, loopback), entry| entry(&format_args!("{address}:{loopback} for port {port}")));
                line(&format_args!("part {instance}: {entries}\n"))
            });
            let shifted =
                moved.iter().format_with("", |(instance, port, was, now), line| line(&format_args!("port {port} of part {instance} moved from {was}, which another process holds, to {now}\n")));
            let wrote = files.iter().format_with("", |file, line| line(&format_args!("file {}\n", file.display())));
            Ok(format!("{listed}{shifted}{wrote}"))
        };
        let mut started = run
            .bounded(async || {
                let installing = zirbana_supervisor::install(&host.home, &[]).await?;
                crate::walk::carried(&Here { host, sizes: document.local.docker }, bound, installing, None, &[]).await?;
                started(document, host, &containers, &instances, bound).await
            })
            .await?;
        printed(Printed::Parts, printing(&started)?.as_bytes())?;
        run.held(async || {
            Err(match started.session.next().await {
                Some(Err(failure)) => DeploymentError::from(failure),
                Some(Ok(_)) | None => DeploymentError::Closed { exchange: Exchange::Hold },
            })
        })
        .await
    }
}
