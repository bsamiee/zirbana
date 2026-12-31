use core::ops::Range;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_monitoring::comparison::{Limits, Sample, Share, Verdict};
use zirbana_provisioning::record::Record;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, ReleaseFilter, ReleaseStatistics};

use super::before;
use super::monitors::{Answers, Monitors};
use crate::DeploymentError;
use crate::host::each;
use crate::operator::Operator;
use crate::state::work::routes::Publication;

// --- [VALUES] --------------------------------------------------------------------------

const PREDECESSOR_PERIODS: u32 = 30;
const NEWEST_PERIODS: u32 = 60;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Compared {
    pub stable: Option<Uuid>,
    pub candidate: Uuid,
    pub share: Share,
    pub since: Timestamp,
    pub looked: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Monitors<'_> {
    fn published(&self, process: &Address, release: Uuid) -> Uuid {
        let members = self.state.replicas.get(process).into_iter().flat_map(|replicas| &replicas.members).filter(|(_, member)| member.fits.contains(&release));
        let copies = members.map(|(name, member)| member.container(name)).collect::<BTreeSet<_>>();
        let mut versions = self.state.publication(process).into_iter().flat_map(|publication| &publication.split);
        versions.find(|(_, version)| version.backends.keys().any(|copy| copies.contains(copy.as_str()))).map_or(release, |(revision, _)| revision.id)
    }

    async fn statistics(&self, process: &ProcessReference, release: Uuid, baseline: Option<Uuid>, during: Range<Timestamp>) -> Result<BTreeMap<String, ReleaseStatistics>, DeploymentError> {
        let origin = ServiceIdentity { name: Some(process.app.name().to_string()), process: Some(process.process.to_string()), deployment: Some(release.to_string()), ..self.operator.origin() };
        let address = Address::from(process);
        let places = self.state.replicas.get(&address).into_iter().flat_map(|replicas| replicas.places.keys().chain(replicas.members.values().map(|member| &member.on)));
        let observers = self.state.entrances_to(&address).chain(places.filter_map(ComputeTarget::try_as_machine_ref)).collect();
        let filter = ReleaseFilter { baseline: baseline.map(|release| release.to_string()), target: Some(address.to_string()), step: SignedDuration::try_from(self.period()).ok() };
        let query = Query { origin, since: Some(during.start), until: Some(during.end), ..Query::from(filter) };
        let Answers { records, unread } = self.query(&observers, query).await?;
        let read = ReleaseStatistics::joined(records);
        let read = read.into_iter().map(|release| ReleaseStatistics { restarts: if unread.is_empty() { release.restarts } else { BTreeMap::new() }, ..release });
        Ok(read.filter_map(|release| Some((release.deployment.clone()?, release))).collect())
    }

    async fn program(
        &self,
        process: &ProcessReference,
        &Compared { stable, candidate, share, since, .. }: &Compared,
        Range { start: from, end: now }: Range<Timestamp>,
    ) -> Result<(Option<Sample>, Sample), DeploymentError> {
        let is_routed = self.state.publication(&process.into()).is_some_and(Publication::is_routed);
        let stable = stable.filter(|_| is_routed).map(|release| self.published(&process.into(), release));
        let begins = before(from, self.period(), PREDECESSOR_PERIODS);
        let visited = stable.filter(|_| f64::from(share) < 1.0);
        let releases = self.statistics(process, candidate, visited, begins..now).await?;
        let beside = visited.and_then(|release| served(&releases, release, begins));
        let stable = match stable.filter(|_| beside.is_none()) {
            Some(release) => {
                let opened = self.state.record(&Address::from(&process.app).child(Segment::Release)).and_then(Record::open).map_or(since, |change| change.at.min(since));
                let begins = before(opened, self.period(), PREDECESSOR_PERIODS);
                served(&self.statistics(process, release, None, begins..opened).await?, release, begins)
            }
            None => beside,
        };
        let sample = releases.get(&candidate.to_string()).map_or_default(|release| Sample::since(release, from));
        let runs = self.state.replicas.get(&process.into()).is_some_and(|replicas| replicas.serving().any(|(_, member)| member.fits.contains(&candidate)));
        let candidate = if is_routed || !runs { sample } else { Sample { requests: None, ..sample } };
        Ok((stable, candidate))
    }
}

impl Operator<'_> {
    pub(crate) async fn serving(&self, app: &Id<{ Kind::App }>, release: Uuid) -> Result<BTreeMap<Address, Sample>, DeploymentError> {
        let state = self.state().await?;
        let (monitors, now) = (self.monitors(&state), Timestamp::now());
        let since = before(now, monitors.period(), PREDECESSOR_PERIODS);
        let routed = state.published().filter(|(_, publication)| publication.is_routed()).filter_map(|(workload, _)| ProcessReference::try_from(&workload).ok());
        let samples = each(routed.filter(|process| process.app == *app), self.run.parallel, async |process| {
            let address = Address::from(&process);
            let release = monitors.published(&address, release);
            let statistics = monitors.statistics(&process, release, None, before(since, monitors.period(), 1)..now).await?;
            Ok::<_, DeploymentError>((address, served(&statistics, release, since).unwrap_or_default()))
        });
        Ok(DeploymentError::collected(samples.await)?.into_iter().collect())
    }

    pub(crate) async fn compare(&self, processes: &[ProcessReference], compared: &Compared, limits: &Limits) -> Result<Verdict, DeploymentError> {
        let state = self.state().await?;
        let (monitors, now) = (self.monitors(&state), Timestamp::now());
        let read = async |from: Timestamp| DeploymentError::collected(each(processes, self.run.parallel, async |process| monitors.program(process, compared, from..now).await).await);
        let newest = |periods: u32| compared.since.max(before(now, monitors.period(), periods).min(compared.looked.unwrap_or(now)));
        let from = newest(NEWEST_PERIODS);
        let programs = read(from).await?;
        let needed = limits.needed(programs.iter().filter_map(|(stable, _)| stable.as_ref()), compared.share);
        let programs = match newest(needed.unwrap_or_default().max(NEWEST_PERIODS)) {
            longer if longer < from => read(longer).await?,
            _ => programs,
        };
        Ok(limits.compare(programs.iter().map(|(stable, candidate)| (stable.as_ref(), candidate))))
    }
}

fn served(statistics: &BTreeMap<String, ReleaseStatistics>, release: Uuid, from: Timestamp) -> Option<Sample> {
    statistics.get(&release.to_string()).filter(|release| !release.periods.is_empty()).map(|release| Sample::since(release, from))
}
