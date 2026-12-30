use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_code_hosts::Commit;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use super::release::Contents;
use super::work::{Infrastructure, Resource, Rewrite};
use super::{Basis, Snapshot, covers, environment_address};
use crate::definition::disclosure::Disclose;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITY]

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: Fingerprint,
    #[schemars(with = "Option<String>")]
    pub source: Option<Commit>,
    pub restores: Option<Uuid>,
    pub reviewed: Option<ReviewedRelease> = None,
    pub publication: Option<Uuid> = None,
}

impl DeploymentIdentity {
    pub(super) fn approval(&self, address: &Address) -> Option<Fingerprint> { self.reviewed.as_ref().filter(|reviewed| reviewed.scope.writes(address)).map(|reviewed| reviewed.fingerprint) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct ReviewedRelease {
    pub fingerprint: Fingerprint,
    pub scope: Scope,
}

// --- [REPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("{}, covering {}", release.revision, covers.iter().format(", "))]
pub struct Committed {
    pub release: DeploymentIdentity,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub covers: BTreeSet<Id<{ Kind::App }>>,
    pub apps: BTreeMap<Id<{ Kind::App }>, Uuid>,
}

impl From<Completed<'_>> for Committed {
    fn from(Completed { completion: Completion { release, at, apps, .. }, running, .. }: Completed<'_>) -> Self {
        Self { release: release.clone(), at: *at, covers: apps.keys().cloned().collect(), apps: running.into_iter().map(|(app, request)| (app.clone(), request)).collect() }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Progress<'state> {
    Unstarted,
    Pending,
    Applied(&'state Completion),
}

// --- [HISTORY]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub(crate) struct Completion {
    pub(crate) release: DeploymentIdentity,
    #[schemars(with = "String")]
    pub(crate) at: Timestamp,
    apps: BTreeMap<Id<{ Kind::App }>, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    returned: BTreeMap<Id<{ Kind::App }>, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    replaces: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) basis: BTreeMap<Address, Fingerprint>,
}

impl Completion {
    const fn key(&self) -> (Timestamp, Revision) { (self.at, self.release.revision) }
}

impl Disclose for Completion {
    fn disclosed(self) -> Self { Self { basis: BTreeMap::new(), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub(super) struct Begun {
    release: DeploymentIdentity,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    awaits_rollouts: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    replaces: BTreeSet<Uuid>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Deployments {
    pending: Option<Begun>,
    completed: Arc<[Completion]>,
}

struct Completed<'history> {
    addresses: Vec<&'history Address>,
    completion: &'history Completion,
    replaced: BTreeMap<&'history Id<{ Kind::App }>, Uuid>,
    running: BTreeMap<&'history Id<{ Kind::App }>, Uuid>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(transparent)]
pub struct Releases(pub(super) BTreeMap<Address, Deployments>);

impl Releases {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    // --- [IDENTITIES]

    pub(crate) fn find(&self, id: Uuid) -> Option<&DeploymentIdentity> {
        let completed = self.0.values().flat_map(|deployments| deployments.completed.iter()).map(|completion| &completion.release);
        self.unfinished().map(|(_, release)| release).chain(completed).find(|release| release.revision.id == id)
    }

    pub(crate) fn get(&self, revision: Revision) -> Option<&DeploymentIdentity> { self.find(revision.id).filter(|release| release.revision == revision) }

    pub(crate) fn progress(&self, revision: Revision) -> Progress<'_> {
        match self.unfinished().find(|(_, release)| release.revision == revision) {
            Some(_) => Progress::Pending,
            None => self.latest().find(|completion| completion.release.revision == revision).map_or(Progress::Unstarted, Progress::Applied),
        }
    }

    // --- [PENDING]

    #[must_use]
    pub fn pending(&self) -> Option<&DeploymentIdentity> { self.unfinished().map(|(_, release)| release).max_by_key(|release| release.revision) }

    pub(crate) fn unfinished(&self) -> impl Iterator<Item = (&Address, &DeploymentIdentity)> {
        self.0.iter().filter_map(|(address, deployments)| Some((address, &deployments.pending.as_ref()?.release)))
    }

    pub(super) fn begun(&self, address: &Address) -> Option<&DeploymentIdentity> { Some(&self.0.get(address)?.pending.as_ref()?.release) }

    pub(crate) fn unsettled(&self, scope: &Scope) -> Option<&DeploymentIdentity> { self.unfinished().find(|(address, _)| scope.covers(address)).map(|(_, release)| release) }

    pub(crate) fn returning(&self) -> Option<(Uuid, BTreeSet<Address>)> {
        let newest = self.unfinished().map(|(_, release)| release).filter(|release| release.restores.is_some()).max_by_key(|release| release.revision)?;
        Some((newest.restores?, self.awaiting(newest).cloned().collect()))
    }

    pub(crate) fn resumed(&self, covered: &BTreeSet<Address>) -> Option<&DeploymentIdentity> {
        let overlaps = |address: &Address| covers(covered, address) || covers([address], &environment_address());
        let pending = self.unfinished().find(|(address, _)| overlaps(address)).map(|(_, release)| (release, self.awaiting(release).collect()));
        let last = || self.timeline().into_iter().rfind(|completed| completed.addresses.iter().any(|address| overlaps(address))).map(|completed| (&completed.completion.release, completed.addresses));
        let (release, addresses) = pending.or_else(last)?;
        addresses.into_iter().eq(covered).then_some(release)
    }

    fn awaiting<'history>(&'history self, release: &'history DeploymentIdentity) -> impl Iterator<Item = &'history Address> {
        self.unfinished().filter(move |(_, pending)| *pending == release).map(|(address, _)| address)
    }

    // --- [COMPLETED]

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.newest().map(|completion| &completion.release) }

    pub(crate) fn newest(&self) -> Option<&Completion> { self.latest().max_by_key(|completion| completion.at) }

    pub(crate) fn whole(&self) -> Option<&DeploymentIdentity> { self.0.get(&environment_address())?.completed.last().map(|completion| &completion.release) }

    #[must_use]
    pub fn has_tested(&self, source: Commit, release: Option<Uuid>) -> bool {
        let whole = self.0.get(&environment_address()).and_then(|deployments| deployments.completed.last());
        let is_asked = |tested: &&Completion| tested.returned.is_empty() && tested.release.source == Some(source) && release.is_none_or(|release| tested.release.revision.id == release);
        whole.filter(is_asked).is_some_and(|tested| {
            let later = self.latest().filter(|completion| completion.key() > tested.key()).map(|completion| &completion.release);
            !later.chain(self.unfinished().map(|(_, release)| release)).any(|release| release.restores.is_some())
        })
    }

    pub(crate) fn published(&self, source: Commit, publication: Uuid) -> bool {
        let mut completed = self.0.get(&environment_address()).into_iter().flat_map(|deployments| deployments.completed.iter());
        completed.any(|Completion { release, returned, .. }| returned.is_empty() && release.source == Some(source) && release.publication == Some(publication))
    }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = Committed> + use<> {
        let newest = self.timeline().into_iter().rev().unique_by(|completed| completed.completion.release.revision);
        newest.map(Committed::from).collect::<Vec<_>>().into_iter()
    }

    fn latest(&self) -> impl Iterator<Item = &Completion> { self.0.values().filter_map(|deployments| deployments.completed.last()) }

    fn timeline(&self) -> Vec<Completed<'_>> {
        let recorded = self.0.iter().flat_map(|(address, deployments)| deployments.completed.iter().map(move |completion| (completion.key(), [(address, completion)])));
        let releases = grouped::<_, _, Vec<_>>(recorded).into_values().scan(BTreeMap::<&Id<{ Kind::App }>, Uuid>::new(), |running, recorded| {
            let (_, completion) = *recorded.first()?;
            let addresses = recorded.into_iter().map(|(address, _)| address).collect::<Vec<_>>();
            let replaced = running.extract_if(.., |app, _| covers(addresses.iter().copied(), &Address::from(*app))).collect();
            running.extend(completion.apps.iter().map(|(app, request)| (app, *request)));
            Some(Completed { addresses, completion, replaced, running: running.clone() })
        });
        releases.collect()
    }

    // --- [CHANGES]

    pub fn begin(&mut self, release: &DeploymentIdentity, covered: &BTreeSet<Address>) -> Result<(), StateFailure> {
        let id = release.revision.id;
        self.find(id).is_none_or(|known| known == release).ok_or_else(|| StateFailure::conflict(&format_args!("release {id}"), "belongs to another deployment"))?;
        let former = self.0.iter().filter(|(address, _)| covers(covered, address)).filter_map(|(_, deployments)| deployments.pending.as_ref());
        let replaces = former.flat_map(|begun| begun.replaces.iter().copied().chain([begun.release.revision.id])).filter(|replaced| *replaced != id).collect::<BTreeSet<_>>();
        self.settle(covered);
        let begun = Begun { release: release.clone(), awaits_rollouts: false, replaces };
        covered.iter().for_each(|address| self.0.entry(address.clone()).or_default().pending = Some(begun.clone()));
        Ok(())
    }

    pub(crate) fn await_rollouts(&mut self, covered: &BTreeSet<Address>) {
        self.0.iter_mut().filter(|(address, _)| covered.contains(*address)).filter_map(|(_, deployments)| deployments.pending.as_mut()).for_each(|begun| begun.awaits_rollouts = true);
    }

    pub(crate) fn is_replaced(&self, release: Uuid) -> bool {
        let replaced = self.0.values().flat_map(|deployments| deployments.pending.iter().map(|begun| &begun.replaces).chain(deployments.completed.iter().map(|completion| &completion.replaces)));
        replaced.flatten().any(|replaced| *replaced == release)
    }

    fn returned(&self, release: Uuid) -> impl Iterator<Item = (Id<{ Kind::App }>, String)> {
        let completed = self.0.values().flat_map(|deployments| deployments.completed.iter()).filter(move |completion| completion.release.revision.id == release);
        completed.flat_map(|completion| completion.returned.clone())
    }

    pub(crate) fn rolling(&self) -> impl Iterator<Item = (&Address, &DeploymentIdentity)> {
        self.0.iter().filter_map(|(address, deployments)| Some((address, &deployments.pending.as_ref().filter(|begun| begun.awaits_rollouts)?.release)))
    }

    fn finish(&mut self, covered: &BTreeSet<Address>) -> Result<Begun, StateFailure> {
        let pending = covered.iter().map(|address| self.0.get(address)?.pending.as_ref()).all_equal_value().ok().flatten().cloned();
        let begun = pending.ok_or_else(|| StateFailure::conflict(&"the release", "requires a pending deployment"))?;
        self.0.iter_mut().filter(|(address, _)| covered.contains(*address)).for_each(|(_, deployments)| deployments.pending = None);
        Ok(begun)
    }

    fn holds(&self, covered: &BTreeSet<Address>, release: &DeploymentIdentity, apps: &BTreeMap<Id<{ Kind::App }>, Uuid>) -> bool {
        let is_last = |address| self.0.get(address).and_then(|deployments| deployments.completed.last()).is_some_and(|last| (&last.release, &last.apps) == (release, apps));
        covered.iter().all(is_last)
    }

    fn complete(&mut self, covered: &BTreeSet<Address>, completion: &Completion) {
        for address in covered {
            let completed = &mut self.0.entry(address.clone()).or_default().completed;
            let earlier = completed.split_last().filter(|(latest, _)| latest.release == completion.release).map_or(&**completed, |(_, earlier)| earlier);
            *completed = earlier.iter().cloned().map(Disclose::disclosed).chain([completion.clone()]).collect();
        }
    }

    fn following(&self) -> Timestamp {
        let following = self.newest().and_then(|newest| newest.at.checked_add(SignedDuration::from_nanos(1)).ok());
        following.map_or_else(Timestamp::now, |following| following.max(Timestamp::now()))
    }

    fn settle(&mut self, covered: &BTreeSet<Address>) {
        self.0.iter_mut().filter(|(address, _)| covers(covered, address)).for_each(|(_, deployments)| deployments.pending = None);
        self.0.retain(|_, deployments| *deployments != Deployments::default());
    }

    fn forget(&mut self, needed: &BTreeSet<Uuid>, is_written: impl Fn(&Address) -> bool) {
        let timeline = self.timeline();
        let forgotten = timeline.iter().rev().scan(false, |is_replaced, Completed { addresses, completion, replaced, running }| {
            let is_lost = |request: &Uuid| !needed.contains(request);
            let has_only_lost = |app: &Id<{ Kind::App }>| [replaced, running].into_iter().all(|apps| apps.get(app).is_some_and(is_lost));
            let is_repeated = addresses.iter().all(|&address| Id::try_from(address).is_ok_and(|app| has_only_lost(&app)));
            let is_forgotten = addresses.iter().all(|address| is_written(address)) && (is_repeated || *is_replaced && running.values().any(is_lost));
            *is_replaced = if is_forgotten { *is_replaced } else { covers(addresses.iter().copied(), &environment_address()) };
            Some(is_forgotten.then(|| completion.key()))
        });
        let forgotten = forgotten.flatten().collect::<BTreeSet<_>>();
        self.0.values_mut().for_each(|deployments| deployments.completed = deployments.completed.iter().filter(|completion| !forgotten.contains(&completion.key())).cloned().collect());
        self.0.retain(|_, deployments| *deployments != Deployments::default());
    }
}

impl Disclose for Releases {
    fn disclosed(self) -> Self {
        let disclosed = |deployments: Deployments| Deployments { completed: deployments.completed.iter().cloned().map(Disclose::disclosed).collect(), ..deployments };
        Self(self.0.into_iter().map(|(address, deployments)| (address, disclosed(deployments))).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    // --- [APPS]

    pub(crate) fn apps(&self) -> impl Iterator<Item = (Id<{ Kind::App }>, &Record<Infrastructure>)> {
        self.records.iter().filter(|(address, _)| address.kind() == Kind::Release).filter_map(|(address, record)| Some((Id::try_from(&address.parent()?).ok()?, record)))
    }

    pub(crate) fn running(&self) -> BTreeMap<Id<{ Kind::App }>, Uuid> { self.apps().filter_map(|(app, record)| Some((app, record.basis()?))).collect() }

    pub(crate) fn archived(&self) -> impl Iterator<Item = (&Address, &Request<Infrastructure>)> {
        self.archived.iter().flat_map(|(app, parts)| {
            let requests = parts.iter().filter_map(|(id, part)| part.records.values().flat_map(Record::requests).find(|request| request.id == *id));
            requests.map(move |request| (app, request))
        })
    }

    pub(crate) fn released(&self) -> impl Iterator<Item = (&Address, &Request<Infrastructure>)> { self.archived().filter(|(_, request)| request.outputs().is_some()) }

    pub(crate) fn runs_of(&self, owner: &Address) -> BTreeMap<Address, String> {
        self.last_runs.iter().filter(|(task, _)| owner.contains(task)).map(|(task, run)| (task.clone(), run.id.clone())).collect()
    }

    // --- [RELEASES]

    #[must_use]
    pub fn is_operated(&self) -> bool { !self.is_stopped() && self.releases.whole().is_some() }

    pub(crate) const fn is_stopped(&self) -> bool { self.stopped.is_some() }

    pub(crate) fn earlier(&self) -> Option<Committed> {
        let recorded = self.apps().filter_map(|(_, record)| record.current.as_ref()).chain(self.released().map(|(_, request)| request));
        let identities = recorded.filter_map(|request| Some((request.id, Contents::work(&request.work)?.identity))).collect::<BTreeMap<_, _>>();
        let versions = |apps: BTreeMap<Id<{ Kind::App }>, Uuid>| apps.into_iter().map(|(app, id)| (app, identities.get(&id).copied().ok_or(id))).collect::<BTreeMap<_, _>>();
        let running = versions(self.running());
        self.releases.history().find(|committed| versions(committed.apps.clone()) != running)
    }

    pub fn commit_release(&mut self, covered: &BTreeSet<Address>) -> Result<DeploymentIdentity, StateFailure> {
        let Begun { release, replaces, .. } = self.releases.finish(covered)?;
        self.stopped = self.stopped.filter(|_| !covered.contains(&environment_address()));
        let apps = self.running().into_iter().filter(|(app, _)| covers(covered, &app.into())).collect::<BTreeMap<_, _>>();
        if !self.releases.holds(covered, &release, &apps) {
            let basis = release.reviewed.as_ref().map(|reviewed| Basis::of(self, reviewed.scope.clone())).transpose()?.map_or_default(|basis| basis.parts);
            let returned = self.returned(release.revision.id).into_iter().filter(|(app, _)| covers(covered, &app.into())).collect::<BTreeMap<_, _>>();
            let holds = release.source.is_some() && !returned.is_empty() && covered.contains(&environment_address());
            self.rollback_hold = self.rollback_hold.or(holds.then_some(release.revision.id));
            self.releases.complete(covered, &Completion { release: release.clone(), at: self.releases.following(), apps, returned, replaces, basis });
        }
        Ok(release)
    }

    pub(crate) fn returned(&self, release: Uuid) -> BTreeMap<Id<{ Kind::App }>, String> {
        let own = self.apps().filter_map(|(app, record)| {
            let request = record.latest.as_ref().filter(|request| request.release == Some(release))?;
            Some((app, request.outcome.as_ref()?.result.as_ref().err()?.clone()))
        });
        self.releases.returned(release).chain(own).collect()
    }

    pub(crate) fn rolled_out(&self) -> Vec<BTreeSet<Address>> {
        let open = self.rollouts().filter_map(|(_, request, _)| request.release).collect::<BTreeSet<_>>();
        let over = self.releases.rolling().filter(|(_, release)| !open.contains(&release.revision.id)).map(|(holder, release)| (release.revision, [holder.clone()]));
        grouped::<_, _, BTreeSet<_>>(over).into_values().collect()
    }

    pub(crate) fn forget_releases(&mut self, needed: &BTreeSet<Uuid>, is_written: impl Fn(&Address) -> bool) {
        self.archived.iter_mut().filter(|(app, _)| is_written(&app.child(Segment::Release))).for_each(|(_, parts)| parts.retain(|(request, _)| needed.contains(request)));
        self.releases.forget(needed, is_written);
    }

    pub fn settle_jobs(&mut self, without: &BTreeSet<Uuid>, is_written: impl Fn(&Address) -> bool) {
        let settled = self.archived().filter(|(app, request)| is_written(app) && without.contains(&request.id)).map(|(app, request)| (app.clone(), [request.id]));
        let settled = grouped::<_, _, BTreeSet<_>>(settled);
        self.without_jobs.retain(|app, _| !is_written(app));
        self.without_jobs.extend(settled);
    }

    pub(crate) fn abandon_release(&mut self) {
        self.releases.settle(&BTreeSet::from([environment_address()]));
        _ = self.stopped.get_or_insert_with(Timestamp::now);
    }
}
