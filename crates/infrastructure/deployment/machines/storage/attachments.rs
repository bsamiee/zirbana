use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use zirbana::machine::Machine;
use zirbana::machine::assets::{Asset, DiskSlot};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{ObjectReference, Observation, PollingBackoff};
use zirbana_compute::addresses;
use zirbana_compute::attachments::{self, Change, Placement, Position};
use zirbana_compute::disks::{self, Disk};
use zirbana_compute::fencing::Halted;
use zirbana_compute::machines::{self, Power};
use zirbana_provisioning::desired::Desired;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Undo, Until};
use zirbana_provisioning::record::Record;
use zirbana_volumes::mounts;

use super::{AssetWork, Observed};
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::accounts::providers::Account;
use crate::changes::comparison::Field;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::boxed;
use crate::machines::aliases::Aliases;
use crate::machines::filesystems::exports;
use crate::operator::Operator;
use crate::state::availability::Availability;
use crate::state::work::Infrastructure;
use crate::state::work::storage::{AttachedServer, Attachment, Detachment, DetachmentStage};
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
    fn place(&self) -> attachments::Attachment { attachments::Attachment { interface: self.interface.clone(), ..(&self.object).into() } }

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

fn servers<'place>(places: impl IntoIterator<Item = &'place attachments::Attachment>) -> BTreeSet<&'place str> { places.into_iter().map(|place| place.machine.as_str()).collect() }

fn described(attachments::Attachment { machine, interface, .. }: &attachments::Attachment) -> String {
    interface.as_ref().map_or_else(|| format!("server `{machine}`"), |interface| format!("server `{machine}` at `{interface}`"))
}

// --- [PLANS]

pub(super) fn changes(place: &Place<'_>, state: &Snapshot) -> impl Iterator<Item = Desired<Infrastructure>> {
    let attachment = place.address.child(Segment::Attachment);
    let release = attachment.child(Segment::Release);
    let open = || state.record(&release).and_then(Record::open)?.work_of::<Detachment>().cloned();
    let detachment = place.detachment(state).or_else(open);
    let needed = iter::once(place.address.clone()).chain(detachment.is_some().then(|| release.clone())).collect_vec();
    let attached = match place.asset.attachment() {
        Some(machine) => {
            let work = Attachment { on: machine.clone(), interface: place.interface.clone() };
            Some(Desired::supplied(attachment, Action::Update, work.into()).needing(needed).needing([machine.into()]))
        }
        None => state.record(&attachment).filter(|record| !record.is_vacant()).map(|_| Desired::withdrawn(attachment).needing(needed)),
    };
    let detachment = detachment.map(|detachment| Desired::recorded(release, detachment.into()).needing([place.address.clone()]));
    attached.into_iter().chain(detachment)
}

// --- [REVIEW]

impl AssetWork<'_> {
    fn refuse_attachment(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.place.address.child(Segment::Attachment), reason) }

    fn target(&self) -> Option<attachments::Attachment> {
        let declared = self.place.asset.attachment().and(self.site.origin.id()).map(|machine| attachments::Attachment { machine: machine.to_owned(), .. });
        let server = self.place.asset.attachment().and(self.place.server.as_ref()).map(attachments::Attachment::from).or(declared)?;
        Some(attachments::Attachment { interface: self.place.interface.clone(), ..server })
    }

    fn position(&self, observed: &AssetDetails) -> Position { Position::of(observed.attachments(), self.place.departing().map(AttachedServer::place).as_ref(), self.target().as_ref()) }

    fn is_attached(&self, found: &Observation<AssetDetails>) -> bool { found.is_ready() && self.position(&found.observed) == Position::Target }

    pub(super) fn attachment(&self, found: &Observation<AssetDetails>) -> Option<(Address, ResourceObservation)> {
        let Place { asset, address, interface, server, recorded } = &self.place;
        let (attached, target, declared) = (found.observed.attachments(), self.target(), asset.attachment());
        let is_concerned = declared.is_some() || recorded.is_some() || !attached.is_empty() && !matches!(asset.origin(), Origin::Existing(_));
        let (is_attached, is_known) = (self.is_attached(found), target.is_some() || declared.is_none());
        let is_recorded = recorded.as_ref().is_some_and(|recorded| declared.is_none() || declared == Some(&recorded.machine) && server.as_ref() == Some(&recorded.object));
        let former = recorded.as_ref().map(AttachedServer::place);
        let current = if is_attached { servers(&target) } else { servers(attached) };
        let occupied = attached.iter().at_most_one().ok().flatten().and_then(|attachment| attachment.interface.as_deref());
        let slot = Field::of("slot", interface.as_ref().filter(|_| !is_attached), recorded.as_ref().and_then(|recorded| recorded.interface.as_deref()), occupied);
        let fields = [
            Field::of("attached", declared.is_some(), is_recorded, is_attached || declared.is_none() && !attached.is_empty()),
            Field::of("attachedTo", is_known.then(|| servers(&target)), servers(&former), current),
            slot.filter(|_| matches!(asset, Asset::Disk(_))),
        ];
        is_concerned.then(|| (address.child(Segment::Attachment), ResourceObservation::compared(fields.into_iter().flatten()).refused(self.refusal(found))))
    }

    fn refusal(&self, found: &Observation<AssetDetails>) -> Option<String> {
        let Place { asset, recorded, .. } = &self.place;
        let (is_existing, is_disk, is_declared) = (matches!(asset.origin(), Origin::Existing(_)), matches!(asset, Asset::Disk(_)), asset.attachment().is_some());
        let zones = found.location.zone.as_deref().zip(self.site.capacity.provider_scope().and_then(|scope| scope.location.zone()));
        let servers = || found.observed.attachments().iter().map(described).join(" and to ");
        match self.position(&found.observed) {
            _ if let Some((zone, declared)) = zones.filter(|(zone, declared)| is_disk && is_declared && zone != declared) =>
                Some(format!("is in zone `{zone}`, and {} is declared in `{declared}`. Set `on` to a machine in the zone of the disk, or declare another disk from a snapshot", self.site.id)),
            Position::Elsewhere if is_disk => {
                let advice = recorded.as_ref().map_or_else(
                    || "no earlier `apply` found it there. Set `on` to that machine, or detach it first".to_owned(),
                    |recorded| format!("the last `apply` recorded it on {} of {}. Attach it there alone, or detach it first", described(&recorded.place()), recorded.machine),
                );
                Some(format!("is attached to {}, and {advice}", servers()))
            }
            Position::Source if is_existing => Some(format!("is attached to {}, and `existing` leaves it there. Use `adopt` to move it", servers())),
            _ if is_existing && is_declared && !self.is_attached(found) => Some("is not attached to its declared machine, and `existing` never changes it. `adopt` takes it over".to_owned()),
            Position::Free | Position::Source | Position::Target | Position::Elsewhere => None,
        }
    }

    // --- [SOURCES]

    async fn source_server<'known>(&'known self, attachment: &AttachedServer, state: &'known Snapshot) -> Result<Source<'known>, DeploymentError> {
        let AttachedServer { machine: id, object, .. } = attachment;
        let machine = self.operator.declared_machine(id, state).ok_or_else(|| {
            let server = &object.identity.id;
            self.refuse_attachment(format!(
                "is still attached to server `{server}` of {id}, which is no longer declared. Stop the server if it still runs, detach the disk at the supplier, then repeat `apply`"
            ))
        })?;
        let account = self.operator.accounts.compute(&machine.capacity, Some(&object.identity.id)).await?;
        let (server, halted) = Halted::read(account.machines(), object).await?;
        Ok(Source { machine, account, server, halted })
    }

    async fn require_stoppable(&self, source: &Source<'_>, detachment: &Detachment, state: &Snapshot) -> Result<(), DeploymentError> {
        let (id, environment) = (&source.machine.id, self.operator.name());
        let reason = match (state.availability(source.machine), &detachment.mount) {
            (Availability::Lost { since, .. }, _) =>
                format!("stays with {id}, lost since {since}, until its supplier shows the server off. `zirbana machine fence {environment} {id}` switches it off"),
            (_, None) => format!("stop {id} before detaching its disk"),
            (_, Some(_)) if source.server.as_ref().is_some_and(|server| server.observed.lifecycle.loses_data_when_stopped()) =>
                format!("stopping {id} can discard its local storage. Stop it after preserving that data"),
            (_, Some(_)) => return Aliases::read(&self.operator, state).await?.exclusive(id.name(), &source.machine.capacity, &detachment.attachment.object),
        };
        Err(self.refuse_attachment(reason))
    }

    fn progress(&self, disk: &Observation<Disk>, attachment: &AttachedServer, halted: Option<Halted>, read_at: Timestamp) -> disks::Detachment {
        disks::Detachment::of(disk, &attachment.place(), self.target().as_ref(), halted, read_at)
    }
}

impl Observed<'_> {
    pub(crate) async fn restarted<'seen>(&self, state: &Snapshot, server: impl Fn(&Name) -> Option<&'seen Observation<machines::Machine>>) -> Result<Option<Name>, DeploymentError> {
        let Self { found: Some(found), work, .. } = self else { return Ok(None) };
        let (Asset::Disk(_), AssetDetails::Disk(disk)) = (work.place.asset, &found.observed) else { return Ok(None) };
        let review = |place: Placement<'_>| place.accepts(disk, &found.identity, &place.machine.location).map_err(|reason| work.refuse_attachment(reason.to_string()));
        let target = work.place.asset.attachment().and_then(|machine| server(machine.name()));
        target.map_or(Ok(()), |target| review(work.place.at(target)))?;
        let Some(detachment) = work.place.detachment(state).filter(|_| work.position(&found.observed) == Position::Source) else { return Ok(None) };
        let read_at = Timestamp::now();
        let source = work.source_server(&detachment.attachment, state).await?;
        source.server.as_ref().map_or(Ok(()), |server| review(detachment.attachment.at(server)))?;
        match work.progress(&found.clone().map(|_| disk.clone()), &detachment.attachment, source.halted.clone(), read_at) {
            disks::Detachment::Blocked => {
                work.require_stoppable(&source, &detachment, state).await?;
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
        let attached = match object.owner {
            None => {
                let found = self.current().await?;
                self.refusal(&found).map_or(Ok(()), |reason| Err(self.refuse_attachment(reason)))?;
                found.observed
            }
            Some(_) => {
                let machine = boxed(|| self.machine()).await?;
                let from = self.place.recorded.as_ref().filter(|_| matches!(self.place.asset, Asset::Address(_))).map(AttachedServer::place);
                self.change_attachment(object, Change::Attach { to: self.place.at(&machine), from: from.as_ref() }, step).await?
            }
        };
        let interface = match attached {
            AssetDetails::Disk(disk) => disk.attached.into_iter().next().and_then(|attachment| attachment.interface),
            AssetDetails::Address(_) | AssetDetails::Snapshot(_) | AssetDetails::Image(_) => self.place.interface.clone(),
        };
        Ok(Outputs::of::<Attachment>(AttachedServer { machine: self.site.id.clone(), object: server.clone(), interface }))
    }

    async fn change_attachment(&self, object: &ObjectReference, change: Change<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<AssetDetails, DeploymentError> {
        Ok(match self.place.asset {
            Asset::Disk(_) => step.change(self.account.storage::<Disk>()?, object, disks::Change::Attachment(change), None).await?.observed.into(),
            Asset::Address(_) | Asset::Snapshot(_) | Asset::Image(_) => step.change(self.account.storage::<addresses::Address>()?, object, change, None).await?.observed.into(),
        })
    }

    pub(super) async fn detach(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let object = self.object.as_ref().filter(|object| object.owner.is_some() && matches!(self.place.asset, Asset::Address(_)));
        let Some((object, former)) = object.zip(self.place.recorded.as_ref()) else { return Ok(Outputs::default()) };
        let declared = self.operator.require(&former.machine).unwrap_or(self.site);
        let account = boxed(|| self.operator.accounts.compute(&declared.capacity, Some(&former.object.identity.id))).await?;
        if let Some(server) = boxed(|| account.machines().recorded(&former.object)).await? {
            self.change_attachment(object, Change::Detach(former.at(&server)), step).await?;
        }
        Ok(Outputs::default())
    }

    pub(super) async fn leave(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let detachment = step.change.work_of::<Detachment>().ok_or_else(|| self.refuse_attachment("has no recorded server to leave"))?;
        let leaving = step.proceed(
            DetachmentStage::Stopping,
            async |step, stage| boxed(|| self.advance(state, detachment, step, stage)).await,
            |stage, _| match stage {
                DetachmentStage::Stopping => Undo::Nothing,
                DetachmentStage::Detaching => Undo::Irreversible,
            },
        );
        leaving.await.map(|()| Outputs::default())
    }

    async fn advance(
        &self,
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
                step.bounded(boxed(|| self.require_stoppable(&source, detachment, state))).await??;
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
                let forced = Change::Release(&halted);
                let [change, forced] = [source.server.as_ref().map_or(forced, |server| Change::Detach(attachment.at(server))), forced].map(disks::Change::Attachment);
                let read_at = Timestamp::now();
                let detached = step.change(disks, self.object()?, change, Some(forced)).await?;
                Ok(if let disks::Detachment::Complete(_) = self.progress(&detached, attachment, None, read_at) { Next::Complete(()) } else { settling() })
            }
        }
    }
}

// --- [HOSTS]

impl Operator<'_> {
    pub(crate) async fn release_departed(&self, state: &Snapshot, host: &Id<{ Kind::Machine }>, connection: &zirbana_machine::Machine, within: Duration) -> Result<(), DeploymentError> {
        exports::withdraw(connection, state.exports().filter(|export| export.work.on != *host), within).await?;
        let server = state.object(&host.into());
        let departed = self.environment.disks.iter().filter(|disk| Asset::Disk(disk).attachment() != Some(host)).filter_map(|disk| {
            let release = Address::from(&disk.id).child(Segment::Attachment).child(Segment::Release);
            let Detachment { attachment, mount } = state.work_of::<Detachment>(&release)?;
            mount.as_ref().filter(|_| Some(&attachment.object) == server)
        });
        Ok(mounts::release(connection, departed.collect_vec(), within).await?)
    }
}
