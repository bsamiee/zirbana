use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::nev;
use tokio::net::UnixStream;
use tokio::task::JoinSet;
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_docker::project;
use zirbana_document::{Container, Document, Keep, LOCAL, Label, Name, Os, Restart, SYSTEM, Start, literal};
use zirbana_plan::{EngineHome, Instance, InstancePort, Own, kept};
use zirbana_shares::SharesError;
use zirbana_state::Record;
use zirbana_supervisor::Change;

use crate::apply::{Here, LocalApply, applied_services, carried_guest, holding_project};
use crate::host::{Host, Run, locked, printed, processors};
use crate::housekeeping::tended;
use crate::plan::{agent, docker, local_daemons, local_resources, needed};
use crate::services::Services;
use crate::session::held;
use crate::walk::Drivers;
use crate::work::routes;
use crate::{DeploymentError, Exchange, Printed};

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Started {
    session: Framed<UnixStream, LinesCodec>,
    work: JoinSet<Result<(), SharesError>>,
    apps: Vec<crate::application::Answer>,
    pub(crate) parts: Vec<Name>,
    pub(crate) record: Record,
    pub(crate) replaced: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
}

pub(crate) enum SessionMode<'plan> {
    Exec,
    Up(&'plan [Vec<Change>]),
}

impl Started {
    pub(crate) async fn wait(&mut self) -> DeploymentError {
        loop {
            let failure = tokio::select! {
                message = self.session.next() => return match message {
                    Some(Err(failure)) => failure.into(),
                    Some(Ok(_)) | None => DeploymentError::Closed { exchange: Exchange::Hold },
                },
                Some(result) = self.work.join_next() => match result {
                    Err(error) => std::io::Error::from(error).into(),
                    Ok(Err(error)) => error.into(),
                    Ok(Ok(())) => DeploymentError::Closed { exchange: Exchange::Hold },
                },
            };
            if self.work.is_empty() {
                return failure;
            }
            tracing::error!(%failure, "PostgreSQL maintenance stopped for one database");
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn started(
    document: &Document,
    host: &Host,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    instances: &[Instance],
    mode: SessionMode<'_>,
    bound: NonZero<usize>,
) -> Result<Started, DeploymentError> {
    let (backend, home, project) = (&document.backend, &host.home, project(&document.backend, &literal!(Name, LOCAL)));
    #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
    let label = Label::try_new(project.to_string()).expect("a project's text");
    let work = routes(instances, backend)?;
    let services = Services::resolve(&project, instances, &document.local.postgres, bound).await?;
    let parts = services.names().cloned().collect::<Vec<_>>();
    let applications = matches!(mode, SessionMode::Up(_)) && !document.apps.is_empty();
    let needs = applications || !containers.is_empty() || !instances.is_empty();
    tended(home, bound).await;
    let guarding = OptionFuture::from(
        (SYSTEM == Os::Macos && zirbana_docker::configured(SYSTEM, EngineHome::User(home))?.is_none()).then(|| locked(kept(EngineHome::User(home), Own::GuestLock), fs_err::File::lock)),
    )
    .await
    .transpose()?;
    carried_guest(document, host, needed(document, host, needs).await?.as_ref()).await?;
    drop(guarding);
    let here = Here { host, sizes: document.local.docker };
    stream::iter(agent(host, document.local.docker.start).await?.iter().flatten()).map(Ok).try_for_each(|change| here.supervised(change)).await?;
    let (session, _) = held(home, &label).await?;
    let converging = OptionFuture::from(needs.then(async || {
        let (docker, daemon) = docker(host).await?.ok_or_else(|| zirbana_docker::stopped(SYSTEM, EngineHome::User(home)))?;
        let holding = holding_project(host, &project).await?;
        Ok::<_, DeploymentError>((docker, daemon, holding))
    }))
    .await
    .transpose()?;
    let (record, replaced) = match &converging {
        Some((docker, daemon, _holding)) => applied_services((docker, daemon), (document, host), (containers, instances), &services, LocalApply::Session, bound).await?,
        None => (Record::default(), BTreeMap::new()),
    };
    if let SessionMode::Up(daemons) = mode {
        crate::walk::carried(&here, bound, Vec::new(), None, daemons).await?;
    }
    let work = work.start(&record)?;
    let apps = match (&converging, applications) {
        (Some((docker, daemon, _holding)), true) => Box::pin(crate::application::launched((docker, daemon, &project), document, host, instances, &record, bound)).await?,
        _ => Vec::new(),
    };
    Ok(Started { session, work, apps, parts, record, replaced })
}

pub async fn up(run: &mut Run, document: &Document, files: &[PathBuf], host: &Host) -> Result<(), DeploymentError> {
    let resources = local_resources(document)?;
    let bound = processors()?;
    let printing = |Started { parts, record, replaced, .. }: &Started| -> Result<String, DeploymentError> {
        let (address, unrecorded) = (Ipv4Addr::LOCALHOST, |instance: &Name| DeploymentError::from(zirbana_plan::PlanError::Unrecorded { instance: instance.clone() }));
        let stored = |instance: &Name| record.instances.get(instance).map(|found| &found.ports).ok_or_else(|| unrecorded(instance));
        let ported = parts.iter().map(|instance| Ok((instance, stored(instance)?)));
        let ported = ported.filter_ok(|(_, ports)| !ports.is_empty()).collect::<Result<Vec<_>, DeploymentError>>()?;
        let current =
            |of, port: NonZero<u16>| stored(of)?.get(&port).ok_or_else(|| DeploymentError::from(zirbana_plan::PlanError::Unported { ports: nev![InstancePort { instance: of.clone(), port }] }));
        let moved = replaced.iter().map(|((instance, port), was)| Ok((instance, port, was, current(instance, *port)?)));
        let moved = moved.collect::<Result<Vec<_>, DeploymentError>>()?;
        let listed = ported.iter().format_with("", |(instance, ports), line| {
            let entries = ports.iter().format_with(", ", |(port, loopback), entry| entry(&format_args!("{address}:{loopback} for port {port}")));
            line(&format_args!("part {instance}: {entries}\n"))
        });
        let shifted = moved.iter().format_with("", |(instance, port, was, now), line| line(&format_args!("port {port} of part {instance} moved from {was}, which another process holds, to {now}\n")));
        let wrote = files.iter().format_with("", |file, line| line(&format_args!("file {}\n", file.display())));
        Ok(format!("{listed}{shifted}{wrote}"))
    };
    let mut started = run
        .bounded(async || {
            let (install, daemons) = local_daemons(document, host, &resources, bound).await?;
            let here = Here { host, sizes: document.local.docker };
            crate::walk::carried(&here, bound, install, None, &[]).await?;
            Box::pin(started(document, host, &resources.containers, &resources.instances, SessionMode::Up(&daemons), bound)).await
        })
        .await?;
    let listing = started.apps.iter().format_with("", |answer, line| line(&format_args!("{answer}\n")));
    printed(Printed::Parts, format!("{}{listing}", printing(&started)?).as_bytes())?;
    run.held(async || Err(started.wait().await)).await
}
