use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{Asset, DiskSlot};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Location, ObjectReference, Observation, PollingBackoff, Provider, is_same};
use zirbana_compute::addresses::{self, Former};
use zirbana_compute::attachments::{self, Move, Placement, Position, Slot};
use zirbana_compute::disks::{self, Disk};
use zirbana_compute::fencing::Halted;
use zirbana_compute::machines::{self, Power};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Undo, Until};
use zirbana_provisioning::record::Record;
use zirbana_volumes::mounts::{self, Mount};

use super::{AssetWork, Observed, compared, observation};
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::accounts::providers::Account;
use crate::changes::observation::ResourceObservation;
use crate::changes::{DesiredAction, DesiredChange};
use crate::errors::refused;
use crate::host::boxed;
use crate::machines::aliases::Aliases;
use crate::machines::connections::Connections;
use crate::state::availability::Availability;
use crate::state::work::storage::{AttachedServer, Attachment, Detachment, DetachmentStage};
use crate::state::work::{Infrastructure, Resource, Work};
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

pub(crate) struct Place<'definition> {
    pub(super) asset: Asset<'definition>,
    pub(super) address: Address,
    pub(super) interface: Option<String>,
    pub(super) server: Option<ObjectReference>,
    pub(super) recorded: Option<AttachedServer>,
}

impl<'definition> Place<'definition> {
    pub(crate) fn of(asset: Asset<'definition>, identities: Identities<'_>) -> Self {
        let address = asset.address();
        let server = machine(asset).and_then(|machine| identities.object(&machine.into()).cloned());
        let recorded = identities.state.outputs::<Attachment>(&address.child(Segment::Attachment)).cloned();
        Self { asset, address, interface: interface(asset), server, recorded }
    }

    pub(crate) fn on(&self) -> Option<&'definition Name> { machine(self.asset).map(Id::name) }

    pub(crate) fn former(&self) -> Option<&Name> { self.recorded.as_ref().map(|attached| attached.machine.name()) }

    pub(crate) fn left(&self) -> Option<&Name> { self.departing().map(|attached| attached.machine.name()) }

    pub(crate) fn meets(&self, other: &Self) -> bool {
        let machines = [other.on(), other.former()];
        self.on().into_iter().chain(self.former()).any(|machine| machines.contains(&Some(machine)))
    }

    fn at<'place>(&'place self, machine: &'place Observation<machines::Machine>) -> Placement<'place> { Placement { machine, interface: self.interface.as_deref() } }

    fn departing(&self) -> Option<&AttachedServer> {
        let stays = |attached: &AttachedServer| machine(self.asset) == Some(&attached.machine) || self.server.as_ref().is_some_and(|server| attached.is_on(server));
        self.recorded.as_ref().filter(|attached| !stays(attached))
    }

    fn detachment(&self, state: &Snapshot) -> Option<Detachment> {
        let is_managed = !matches!(self.asset.origin(), Origin::Existing(_));
        let attachment = self.departing().filter(|_| is_managed && matches!(self.asset, Asset::Disk(_)))?;
        let mount = attachment.mounted(state, &self.address).filter(|_| attachment.object.owner.is_some()).map(|(_, mounted)| mounted.mount.clone());
        Some(Detachment { attachment: attachment.clone(), mount })
    }
}

impl AttachedServer {
    fn slot(&self) -> Slot<'_> { Slot { interface: self.interface.as_deref(), ..server_slot(&self.object) } }

    fn at<'place>(&'place self, machine: &'place Observation<machines::Machine>) -> Placement<'place> { Placement { machine, interface: self.interface.as_deref() } }

    fn is_on(&self, server: &ObjectReference) -> bool {
        let ObjectReference { identity, account, scope, .. } = &self.object;
        (identity, account, scope) == (&server.identity, &server.account, &server.scope)
    }
}

// --- [SOURCES]

struct Source<'known> {
    machine: &'known Machine,
    account: Account,
    server: Option<Observation<machines::Machine>>,
    halted: Option<Halted>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

fn machine(asset: Asset<'_>) -> Option<&Id<{ Kind::Machine }>> {
    match asset {
        Asset::Image(image) => Some(&image.machine),
        Asset::Address(_) | Asset::Disk(_) | Asset::Snapshot(_) => asset.attachment(),
    }
}

fn interface(asset: Asset<'_>) -> Option<String> {
    match asset {
        Asset::Disk(disk) => disk.slot.as_ref().map(|slot| match slot {
            DiskSlot::Device(name) => name.to_string(),
            DiskSlot::Lun(index) => index.to_string(),
        }),
        Asset::Address(address) => address.interface.as_ref().map(ToString::to_string),
        Asset::Snapshot(_) | Asset::Image(_) => None,
    }
}

fn server_slot(object: &ObjectReference) -> Slot<'_> { Slot { machine: &object.identity.id, location: object.scope.as_ref().map(|scope| &scope.location), .. } }

fn servers<'slot>(slots: impl IntoIterator<Item = Slot<'slot>>) -> BTreeSet<&'slot str> { slots.into_iter().map(|slot| slot.machine).collect() }

fn described(Slot { machine, interface, .. }: Slot<'_>) -> String { interface.map_or_else(|| format!("server `{machine}`"), |interface| format!("server `{machine}` at `{interface}`")) }

pub(super) fn accepts(disk: &Address, provider: Provider, found: &Observation<AssetDetails>, location: &Location, place: Placement<'_>) -> Result<(), DeploymentError> {
    let AssetDetails::Disk(observed) = &found.observed else { return Err(refused(disk, "the supplier did not report a disk")) };
    place.accepts(provider, observed, &found.identity, location).map_err(|reason| refused(disk, reason.to_string()))
}

// --- [PLANS]

pub(super) fn changes(place: &Place<'_>, state: &Snapshot) -> impl Iterator<Item = DesiredChange> {
    let attachment = place.address.child(Segment::Attachment);
    let release = attachment.child(Segment::Release);
    let open = || Detachment::work(&state.record(&release).and_then(Record::open)?.work).cloned();
    let detachment = place.detachment(state).or_else(open);
    let needed = iter::once(place.address.clone()).chain(detachment.is_some().then(|| release.clone())).collect_vec();
    let attached = match place.asset.attachment() {
        Some(machine) => {
            let work = Attachment { machine: machine.clone(), interface: place.interface.clone() };
            Some(DesiredChange::new(attachment, DesiredAction::Supplied(Action::Update), work.into()).needing(needed).needing([machine.into()]))
        }
        None if state.record(&attachment).is_some_and(|record| !record.is_vacant()) => Some(DesiredChange::new(attachment, DesiredAction::Withdrawn, Work::None).needing(needed)),
        None => None,
    };
    let detachment = detachment.map(|detachment| DesiredChange::new(release, DesiredAction::Recorded, detachment.into()).needing([place.address.clone()]));
    attached.into_iter().chain(detachment)
}

// --- [REVIEW]

impl AssetWork<'_> {
    fn refuse_attachment(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.place.address.child(Segment::Attachment), reason) }

    fn target(&self) -> Option<Slot<'_>> {
        let declared = self.place.asset.attachment().and(self.site.origin.id()).map(|machine| Slot { machine, .. });
        let server = self.place.asset.attachment().and(self.place.server.as_ref()).map(server_slot).or(declared)?;
        Some(Slot { interface: self.place.interface.as_deref(), ..server })
    }

    fn position(&self, observed: &AssetDetails) -> Position {
        let change = Move { source: self.place.departing().map(AttachedServer::slot), target: self.target() };
        match observed {
            AssetDetails::Disk(disk) => disk.position(self.provider(), change),
            AssetDetails::Address(address) => address.position(self.provider(), change),
            AssetDetails::Snapshot(_) | AssetDetails::Image(_) => Position::Free,
        }
    }

    fn occupied_interface(&self, observed: &AssetDetails) -> Option<String> {
        match observed {
            AssetDetails::Disk(disk) => disk.attached.first()?.interface.clone(),
            AssetDetails::Address(_) | AssetDetails::Snapshot(_) | AssetDetails::Image(_) => self.place.interface.clone(),
        }
    }

    pub(super) fn attachment(&self, found: &Observation<AssetDetails>) -> Option<(Address, ResourceObservation)> {
        let (attached, recorded, target) = (found.observed.attachments(), self.place.recorded.as_ref(), self.target());
        let is_attachable = matches!(self.place.asset, Asset::Disk(_) | Asset::Address(_));
        let is_concerned = self.place.asset.attachment().is_some() || recorded.is_some() || !attached.is_empty();
        let is_known = target.is_some() || self.place.asset.attachment().is_none();
        let attached_to =
            compared("attachedTo", [is_known.then(|| servers(target)), Some(servers(recorded.map(AttachedServer::slot))), Some(servers(attached.iter().map(attachments::Attachment::slot)))]);
        let occupied = attached.iter().at_most_one().ok().flatten().and_then(|attachment| attachment.interface.as_deref());
        let slot = compared("slot", [self.place.interface.as_deref(), recorded.and_then(|recorded| recorded.interface.as_deref()), occupied]);
        let fields = attached_to.into_iter().chain(slot.filter(|_| matches!(self.place.asset, Asset::Disk(_))));
        (is_attachable && is_concerned).then(|| (self.place.address.child(Segment::Attachment), observation(self.review_attachment(found), fields)))
    }

    fn review_attachment(&self, found: &Observation<AssetDetails>) -> Result<BTreeSet<String>, String> {
        let Place { asset, server, recorded, .. } = &self.place;
        let (position, is_existing, is_disk) = (self.position(&found.observed), matches!(asset.origin(), Origin::Existing(_)), matches!(asset, Asset::Disk(_)));
        let zones = found.location.zone.as_deref().zip(self.site.capacity.provider_scope().and_then(|scope| scope.location.zone()));
        let apart = zones.filter(|(zone, declared)| is_disk && asset.attachment().is_some() && !is_same(self.provider(), zone, declared));
        apart.map_or(Ok(()), |(zone, declared)| {
            Err(format!("is in zone `{zone}`, and {} is declared in `{declared}`. Set `on` to a machine in the zone of the disk, or declare another disk from a snapshot", self.site.id))
        })?;
        let servers = || found.observed.attachments().iter().map(|attachment| described(attachment.slot())).join(" and to ");
        let is_attached = found.ready && position == Position::Target;
        match position {
            Position::Elsewhere if is_existing && asset.attachment().is_none() && self.place.departing().is_none() => return Ok(BTreeSet::new()),
            Position::Elsewhere | Position::Several if is_disk => {
                let advice = recorded.as_ref().map_or_else(
                    || "no earlier `apply` found it there. Set `on` to that machine, or detach it first".to_owned(),
                    |recorded| format!("the last `apply` recorded it on {} of {}. Attach it there alone, or detach it first", described(recorded.slot()), recorded.machine),
                );
                Err(format!("is attached to {}, and {advice}", servers()))
            }
            Position::Source if is_existing => Err(format!("is attached to {}, and `existing` leaves it there. Use `adopt` to move it", servers())),
            _ if is_existing && asset.attachment().is_some() && !is_attached => Err("is not attached to its declared machine, and `existing` never changes it. `adopt` takes it over".to_owned()),
            Position::Free | Position::Source | Position::Target | Position::Elsewhere | Position::Several => Ok(()),
        }?;
        let is_recorded = recorded.as_ref().is_some_and(|recorded| asset.attachment() == Some(&recorded.machine) && server.as_ref() == Some(&recorded.object));
        let is_in_slot = recorded.as_ref().is_none_or(|recorded| recorded.interface == self.occupied_interface(&found.observed));
        let differing = [("attachedTo", is_attached && is_recorded), ("slot", !is_attached || is_in_slot)];
        Ok(differing.into_iter().filter(|(_, is_current)| !is_current).map(|(field, _)| field.to_owned()).collect())
    }

    // --- [SOURCES]

    async fn source_server<'known>(&'known self, attachment: &AttachedServer, state: &'known Snapshot) -> Result<Source<'known>, DeploymentError> {
        let AttachedServer { machine: id, object, .. } = attachment;
        let mut machines = self.environment.machines.iter().chain(state.declared.iter().flat_map(|applied| &applied.machines));
        let machine = machines.find(|machine| machine.id == *id).ok_or_else(|| {
            let server = &object.identity.id;
            self.refuse_attachment(format!(
                "is still attached to server `{server}` of {id}, which is no longer declared. Stop the server if it still runs, detach the disk at the supplier, then repeat `apply`"
            ))
        })?;
        let account = self.accounts.compute(&machine.capacity, Some(&object.identity.id)).await?;
        let read_at = Timestamp::now();
        let server = account.machines().recorded(object).await?;
        let halted = match &server {
            Some(server) => Halted::of(server, read_at),
            None => Halted::read(account.machines(), object).await?,
        };
        Ok(Source { machine, account, server, halted })
    }

    async fn require_stoppable(&self, source: &Source<'_>, detachment: &Detachment, connections: &Connections<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let (id, environment) = (&source.machine.id, self.environment.id.name());
        let reason = match (state.availability(source.machine), &detachment.mount) {
            (Availability::Lost { since, .. }, _) =>
                format!("stays with {id}, lost since {since}, until its supplier shows the server off. `zirbana machine fence {environment} {id}` switches it off"),
            (_, None) => format!("stop {id} before detaching its disk"),
            (_, Some(_)) if source.server.as_ref().is_some_and(|server| server.observed.lifecycle.loses_data_when_stopped()) =>
                format!("stopping {id} can discard its local storage. Stop it after preserving that data"),
            (_, Some(_)) => return Aliases::read(connections, state).await?.exclusive(id.name(), &source.machine.capacity, &detachment.attachment.object),
        };
        Err(self.refuse_attachment(reason))
    }

    fn progress(&self, disk: &Observation<Disk>, attachment: &AttachedServer, halted: Option<Halted>, read_at: Timestamp) -> disks::Detachment {
        let [source, target] = [Some(attachment.slot()), self.target()].map(|slot| slot.map(|slot| Slot { interface: None, ..slot }));
        disks::Detachment::of(self.provider(), disk, Move { source, target }, halted, read_at)
    }
}

impl Observed<'_> {
    pub(crate) async fn restarted<'seen>(
        &self,
        connections: &Connections<'_>,
        state: &Snapshot,
        server: impl Fn(&Name) -> Option<&'seen Observation<machines::Machine>>,
    ) -> Result<Option<Name>, DeploymentError> {
        let Self { found: Some(found), work, .. } = self else { return Ok(None) };
        let (Asset::Disk(_), AssetDetails::Disk(disk)) = (work.place.asset, &found.observed) else { return Ok(None) };
        let review = |place: Placement<'_>| accepts(&work.place.address.child(Segment::Attachment), work.provider(), found, &place.machine.location, place);
        let target = work.place.asset.attachment().and_then(|machine| server(machine.name()));
        target.map_or(Ok(()), |target| review(work.place.at(target)))?;
        let Some(detachment) = work.place.detachment(state).filter(|_| work.position(&found.observed) == Position::Source) else { return Ok(None) };
        let read_at = Timestamp::now();
        let source = work.source_server(&detachment.attachment, state).await?;
        source.server.as_ref().map_or(Ok(()), |server| review(detachment.attachment.at(server)))?;
        match work.progress(&found.clone().map(|_| disk.clone()), &detachment.attachment, source.halted.clone(), read_at) {
            disks::Detachment::Blocked => {
                work.require_stoppable(&source, &detachment, connections, state).await?;
                let current = server(source.machine.id.name()).filter(|server| server.identity == detachment.attachment.object.identity);
                Ok(current.map(|_| source.machine.id.name().clone()))
            }
            disks::Detachment::Complete(_) | disks::Detachment::Ready(_) | disks::Detachment::Underway | disks::Detachment::Elsewhere => Ok(None),
        }
    }
}

// --- [STEPS]

impl AssetWork<'_> {
    pub(super) async fn attach(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (object, server) = (self.object()?, self.server()?);
        let interface = match self.place.asset {
            _ if object.owner.is_none() => {
                let found = self.current().await?;
                self.review_attachment(&found).map_err(|reason| self.refuse_attachment(reason))?;
                self.occupied_interface(&found.observed)
            }
            Asset::Address(_) => {
                let machine = boxed(|| self.machine()).await?;
                boxed(|| self.reassign(step, Some(&machine))).await?;
                self.place.interface.clone()
            }
            Asset::Disk(_) => {
                let machine = boxed(|| self.machine()).await?;
                let attached = step.change(self.account.storage::<Disk>()?, object, disks::Change::Attach(self.place.at(&machine)), None).await?;
                attached.observed.attached.into_iter().next().and_then(|attachment| attachment.interface)
            }
            Asset::Snapshot(_) | Asset::Image(_) => return Err(self.refuse_attachment("the asset cannot attach to a machine")),
        };
        Ok(Attachment::complete(AttachedServer { machine: self.site.id.clone(), object: server.clone(), interface }, ()))
    }

    pub(super) async fn detach(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        if let (Asset::Address(_), Some(ObjectReference { owner: Some(_), .. })) = (self.place.asset, &self.object) {
            boxed(|| self.reassign(step, None)).await?;
        }
        Ok(Outputs::default())
    }

    async fn reassign(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, target: Option<&Observation<machines::Machine>>) -> Result<(), DeploymentError> {
        let (addresses, object) = (self.account.storage::<addresses::Address>()?, self.object()?);
        let reading = self.place.recorded.as_ref().map(async |former| {
            let declared = self.environment.machines.iter().find(|declared| declared.id == former.machine).unwrap_or(self.site);
            let account = self.accounts.compute(&declared.capacity, Some(&former.object.identity.id)).await?;
            Ok::<_, DeploymentError>((former, account.machines().recorded(&former.object).await?))
        });
        let former = OptionFuture::from(reading).await.transpose()?;
        let former = former.as_ref().map(|(former, server)| server.as_ref().map_or(Former::Gone(&former.object.identity.id), |server| Former::Machine(former.at(server))));
        for change in addresses::Change::between(self.provider(), addresses.capabilities(), former, target.map(|machine| self.place.at(machine))) {
            step.change(addresses, object, change, None).await?;
        }
        Ok(())
    }

    pub(super) async fn leave(&self, connections: &Connections<'_>, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let detachment = Detachment::work(&step.change.work).ok_or_else(|| self.refuse_attachment("has no recorded server to leave"))?;
        let leaving = step.proceed(
            DetachmentStage::Stopping,
            async |step, stage| boxed(|| self.advance(connections, state, detachment, step, stage)).await,
            |stage, _| match stage {
                DetachmentStage::Stopping => Undo::Nothing,
                DetachmentStage::Detaching => Undo::Irreversible,
            },
        );
        leaving.await.map(|()| Outputs::default())
    }

    async fn advance(
        &self,
        connections: &Connections<'_>,
        state: &Snapshot,
        detachment: &Detachment,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        stage: DetachmentStage,
    ) -> Result<Next<DetachmentStage, ()>, DeploymentError> {
        let (disks, attachment) = (self.account.storage::<Disk>()?, &detachment.attachment);
        let settling = || {
            let until = Until::After(PollingBackoff::from(disks.limits().pauses).after(None));
            Next::Wait { stage, until, reason: "its supplier still works on the disk".to_owned() }
        };
        let read_at = Timestamp::now();
        let disk = step.bounded(disks.require(self.object()?)).await??;
        if let disks::Detachment::Complete(_) = self.progress(&disk, attachment, None, read_at) {
            return Ok(Next::Complete(()));
        }
        let source = step.bounded(boxed(|| self.source_server(attachment, state))).await??;
        match (self.progress(&disk, attachment, source.halted.clone(), read_at), stage) {
            (disks::Detachment::Complete(_), _) => Ok(Next::Complete(())),
            (disks::Detachment::Elsewhere, _) => Err(self.refuse_attachment("is attached to another server than recorded. Detach it there first")),
            (disks::Detachment::Underway, _) => Ok(settling()),
            (disks::Detachment::Ready(_), DetachmentStage::Stopping) => Ok(Next::Stage(DetachmentStage::Detaching)),
            (disks::Detachment::Blocked, DetachmentStage::Detaching) => Ok(Next::Stage(DetachmentStage::Stopping)),
            (disks::Detachment::Blocked, DetachmentStage::Stopping) => {
                step.bounded(boxed(|| self.require_stoppable(&source, detachment, connections, state))).await??;
                let read_at = Timestamp::now();
                let stopped = step.change(source.account.machines(), &attachment.object, machines::Change::Power(Power::Off), None).await?;
                Ok(match Halted::of(&stopped, read_at) {
                    Some(_) => Next::Stage(DetachmentStage::Detaching),
                    None => stopped.observed.recovery.as_ref().map_or_else(settling, |recovery| {
                        let reason = format!("nothing proves that server `{}`, {recovery}, stays off", attachment.object.identity.id);
                        Next::Wait { stage, until: Until::Action, reason }
                    }),
                })
            }
            (disks::Detachment::Ready(halted), DetachmentStage::Detaching) => {
                let forced = disks::Change::ForceDetach(&halted);
                let change = source.server.as_ref().map_or(forced, |server| disks::Change::Detach(attachment.at(server)));
                let read_at = Timestamp::now();
                let detached = step.change(disks, self.object()?, change, Some(forced)).await?;
                Ok(if let disks::Detachment::Complete(_) = self.progress(&detached, attachment, None, read_at) { Next::Complete(()) } else { settling() })
            }
        }
    }
}

// --- [HOSTS]

pub(crate) async fn unmount_departed(
    environment: &Environment,
    state: &Snapshot,
    host: &Id<{ Kind::Machine }>,
    connection: &zirbana_machine::Machine,
    within: Duration,
) -> Result<(), DeploymentError> {
    let server = state.object(&host.into());
    let departed = environment.disks.iter().filter(|disk| Asset::Disk(disk).attachment() != Some(host)).filter_map(|disk| {
        let release = Address::from(&disk.id).child(Segment::Attachment).child(Segment::Release);
        let Detachment { attachment, mount } = Detachment::work(state.work(&release)?)?;
        mount.clone().filter(|_| Some(&attachment.object) == server).map(Mount::from)
    });
    Ok(mounts::release(connection, &departed.collect_vec(), within).await?)
}
