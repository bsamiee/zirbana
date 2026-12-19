use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use bollard::models::{ContainerCreateBody, Mount, MountPoint, MountType, MountVolumeOptions};
use bollard::query_parameters::{InspectImageOptions, RenameContainerOptions};
use futures::future;
use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use validated::Validated;
use zirbana_document::Ready;
use zirbana_plan::OWN;

use crate::container::{Gate, Wanted};
use crate::convergence::{begun, container_labels, create, discarded, gone, inspect_container, installed, retired, same_revision, upload};
use crate::endpoint::Docker;
use crate::probe::ready_for;
use crate::project::{Label, labelled};
use crate::{DockerError, Held, Holder, Unready};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Replacement {
    incoming: String,
    running: String,
    stopped: String,
}

impl Replacement {
    pub(crate) fn new(name: &str) -> Self {
        let key = hex::encode(Hash::hash(name.as_bytes()));
        Self { incoming: format!("{OWN}cutover.incoming.{key}"), running: format!("{OWN}cutover.running.{key}"), stopped: format!("{OWN}cutover.stopped.{key}") }
    }

    pub(crate) fn incoming(&self) -> &str { &self.incoming }

    pub(crate) fn previous(&self) -> impl Iterator<Item = &str> { [self.running.as_str(), &self.stopped].into_iter() }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> { self.previous().chain([self.incoming()]) }

    pub(crate) async fn restored(&self, docker: &Docker, wanted: &Wanted, id: &str, current: Option<Existing>) -> Result<Option<Existing>, NEVec<DockerError>> {
        let (formerly_running, formerly_stopped) = future::join(owned(docker, wanted, &self.running), owned(docker, wanted, &self.stopped)).await;
        let (running, stopped) = Validated::from(formerly_running).map2(Validated::from(formerly_stopped), |left, right| (left, right)).ok()?;
        let Some((prior, was_running)) = self.predecessor(running, stopped)? else { return Ok(current) };
        if prior.id != id {
            return Err(held(&wanted.name, Some(prior.id)).into());
        }
        self.restore(docker, wanted, id, current.as_ref().map(|entry| entry.id.as_str()), was_running).await?;
        Ok(Some(Existing { running: was_running, ..prior }))
    }

    pub(crate) async fn replaced(&self, docker: &Docker, wanted: &Wanted, id: &str) -> Result<(), NEVec<DockerError>> {
        let (named, preparation, formerly_running, formerly_stopped) =
            future::join4(owned(docker, wanted, &wanted.name), owned(docker, wanted, &self.incoming), owned(docker, wanted, &self.running), owned(docker, wanted, &self.stopped)).await;
        let (canonical, incoming, running, stopped) = Validated::from(named)
            .map4(Validated::from(preparation), Validated::from(formerly_running), Validated::from(formerly_stopped), |live, candidate, left, right| (live, candidate, left, right))
            .ok()?;
        let predecessor = self.predecessor(running, stopped)?;
        let current_id = canonical.as_ref().map(|entry| entry.id.as_str());
        let active = match predecessor {
            Some((prior, was_running)) => {
                if prior.id != id {
                    let slot = if was_running { &self.running } else { &self.stopped };
                    return Err(held(slot, Some(prior.id)).into());
                }
                if let Some(staging) = incoming {
                    discarded(docker, &staging.id).await?;
                }
                if let Some(candidate) = canonical.as_ref().filter(|entry| entry.revision) {
                    let address = if was_running { &self.running } else { &self.stopped };
                    docker.stop_container(address, None).await.map_err(DockerError::from)?;
                    let result = begun(docker, wanted, &candidate.id).await;
                    return self.settled(docker, wanted, (id, was_running), &candidate.id, result).await;
                }
                self.restore(docker, wanted, id, current_id, was_running).await?;
                Some((prior, was_running))
            }
            None => {
                if current_id.is_some_and(|observed| observed != id) {
                    return Err(held(&wanted.name, current_id.map(str::to_owned)).into());
                }
                if let Some(staging) = incoming {
                    discarded(docker, &staging.id).await?;
                }
                canonical.map(|entry| {
                    let was_running = entry.running;
                    (entry, was_running)
                })
            }
        };
        let Some((previous, was_running)) = active else { return installed(docker, wanted).await };
        let body = replacement_body(docker, wanted, &previous.mounts).await?;
        let candidate = create(docker, &self.incoming, wanted, Some(body)).await?;
        if let Err(failure) = upload(docker, &candidate, &wanted.uploads).await {
            let mut failures = nev![failure];
            failures.extend(discarded(docker, &candidate).await.err());
            return Err(failures);
        }
        let slot = if was_running { &self.running } else { &self.stopped };
        let departed = if previous.auto_remove { retired(docker, &previous.id).await } else { renamed(docker, &previous.id, slot).await };
        if let Err(failure) = departed {
            let mut failures = nev![failure];
            failures.extend(discarded(docker, &candidate).await.err());
            return Err(failures);
        }
        let result = async {
            if !previous.auto_remove {
                docker.stop_container(slot, None).await.map_err(DockerError::from)?;
            }
            renamed(docker, &candidate, &wanted.name).await?;
            begun(docker, wanted, &candidate).await
        }
        .await;
        match (previous.auto_remove, result) {
            (true, Err(mut failures)) => {
                failures.extend(discarded(docker, &candidate).await.err());
                Err(failures)
            }
            (true, Ok(())) => Ok(()),
            (false, result) => self.settled(docker, wanted, (&previous.id, was_running), &candidate, result).await,
        }
    }

    fn predecessor(&self, running: Option<Existing>, stopped: Option<Existing>) -> Result<Option<(Existing, bool)>, DockerError> {
        match (running, stopped) {
            (Some(prior), None) => Ok(Some((prior, true))),
            (None, Some(prior)) => Ok(Some((prior, false))),
            (None, None) => Ok(None),
            (Some(prior), Some(_)) => Err(held(&self.running, Some(prior.id))),
        }
    }

    async fn settled(&self, docker: &Docker, wanted: &Wanted, (previous, running): (&str, bool), candidate: &str, result: Result<(), NEVec<DockerError>>) -> Result<(), NEVec<DockerError>> {
        match result {
            Ok(()) => Ok(gone(docker.remove_container(previous, None).await).map(drop)?),
            Err(mut failures) => {
                if let Err(restoring) = self.restore(docker, wanted, previous, Some(candidate), running).await {
                    failures.extend(restoring);
                }
                Err(failures)
            }
        }
    }

    async fn restore(&self, docker: &Docker, wanted: &Wanted, previous: &str, candidate: Option<&str>, running: bool) -> Result<(), NEVec<DockerError>> {
        if let Some(candidate) = candidate {
            retired(docker, candidate).await?;
        }
        if running {
            docker.stop_container(&self.running, None).await.map_err(DockerError::from)?;
            resumed(docker, previous, &wanted.name, Some(wanted)).await?;
        }
        Ok(renamed(docker, previous, &wanted.name).await?)
    }
}

pub(crate) struct Existing {
    pub(crate) id: String,
    pub(crate) running: bool,
    pub(crate) auto_remove: bool,
    pub(crate) mounts: Vec<MountPoint>,
    revision: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn owned(docker: &Docker, wanted: &Wanted, name: &str) -> Result<Option<Existing>, DockerError> {
    inspect_container(docker, name)
        .await?
        .map(|container| {
            let actual = container_labels(&container);
            let expected = wanted.body.labels.as_ref();
            let same = |key| labelled(actual, key) == labelled(expected, key);
            let identity = [Label::Project, Label::Name].into_iter().all(|key| labelled(expected, key).is_some() && same(key));
            let scope = labelled(actual, Label::Home).is_none_or(|owner| labelled(expected, Label::Home) == Some(owner));
            let app = labelled(expected, Label::Application).is_none() || [Label::Session, Label::Home, Label::Engine].into_iter().all(same);
            if !(identity && scope && same(Label::Application) && app) {
                return Err(held(name, container.id));
            }
            let revision = same_revision(wanted, &container);
            let id = container.id.ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() })?;
            let running = container.state.is_some_and(|state| state.running == Some(true) || state.restarting == Some(true));
            let auto_remove = container.host_config.is_some_and(|host| host.auto_remove == Some(true));
            Ok(Existing { id, running, auto_remove, mounts: container.mounts.unwrap_or_default(), revision })
        })
        .transpose()
}

fn held(name: &str, id: Option<String>) -> DockerError { DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Container(id) }]) }

pub async fn replacement_body(docker: &Docker, wanted: &Wanted, previous: &[MountPoint]) -> Result<Box<ContainerCreateBody>, DockerError> {
    let mut body = Box::new(wanted.body.clone());
    let held = previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| Some((mount.name.as_deref()?, mount.destination.as_deref()?, mount.rw)));
    let held = held.collect::<Vec<_>>();
    if !held.is_empty() {
        let mounts = body.host_config.get_or_insert_default().mounts.get_or_insert_default();
        let sources = held.iter().map(|(source, _, _)| *source).collect::<BTreeSet<_>>();
        mounts
            .iter_mut()
            .filter(|mount| mount.typ == Some(MountType::VOLUME) && mount.source.as_deref().is_some_and(|source| sources.contains(source)))
            .for_each(|mount| mount.volume_options.get_or_insert_default().no_copy = Some(true));
        let targets = mounts.iter().filter_map(|mount| mount.target.as_deref()).collect::<BTreeSet<_>>();
        let inherited = held.into_iter().filter(|(_, target, _)| !targets.contains(target)).collect::<Vec<_>>();
        if !inherited.is_empty() {
            let image = docker.inspect_image(&wanted.image.name, None::<InspectImageOptions>).await?;
            let configured = image.config.and_then(|config| config.volumes).into_iter().flatten().collect::<BTreeSet<_>>();
            mounts.extend(inherited.into_iter().filter(|(_, target, _)| configured.contains(*target)).map(|(source, target, rw)| Mount {
                typ: Some(MountType::VOLUME),
                source: Some(source.to_owned()),
                target: Some(target.to_owned()),
                read_only: rw.map(|rw| !rw),
                volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
                ..Mount::default()
            }));
        }
    }
    Ok(body)
}

pub(crate) async fn renamed(docker: &Docker, id: &str, name: &str) -> Result<(), DockerError> { Ok(docker.rename_container(id, RenameContainerOptions { name: name.to_owned() }).await?) }

pub(crate) async fn resumed(docker: &Docker, id: &str, name: &str, desired: Option<&Wanted>) -> Result<(), NEVec<DockerError>> {
    let observed = docker.inspect_container(id, None).await.map_err(DockerError::from)?;
    let labels = container_labels(&observed);
    let probe = labelled(labels, Label::Probe)
        .map(str::parse::<Ready<NonZero<u16>>>)
        .transpose()
        .map_err(|source| DockerError::Io(io::Error::new(io::ErrorKind::InvalidData, format!("stored readiness of {name}: {source}"))))?;
    let probe = match probe {
        Some(Ready::Probe { within, probe }) => Some(Gate { within, probe }),
        Some(Ready::Notify) => None,
        None => desired.filter(|wanted| labelled(wanted.body.labels.as_ref(), Label::Readiness) == labelled(labels, Label::Readiness)).and_then(|wanted| wanted.gate.clone()),
    };
    docker.start_container(id, None).await.map_err(DockerError::from)?;
    match probe {
        Some(gate) => ready_for(docker, name, id, &gate).await,
        None => {
            let current = docker.inspect_container(id, None).await.map_err(DockerError::from)?;
            current
                .state
                .is_some_and(|state| state.running == Some(true) && state.restarting != Some(true))
                .then_some(())
                .ok_or_else(|| DockerError::Unready { name: name.to_owned(), reason: Unready::Exited }.into())
        }
    }
}
