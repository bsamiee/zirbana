use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_monitoring::comparison::{Limits, Requests, Sample, Share, Verdict};
use zirbana_provisioning::record::Record;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, ReleaseFilter, ReleaseStatistics};

use super::collection;
use super::metrics::machine_service;
use super::stores::{Answers, entrances};
use crate::DeploymentError;
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::state::Snapshot;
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

struct Program {
    stable: Option<Sample>,
    candidate: Sample,
}

struct Reader<'run> {
    operator: &'run Operator<'run>,
    named: &'run Environment,
    state: Snapshot,
    period: Duration,
    now: Timestamp,
}

impl<'run> Reader<'run> {
    async fn open(operator: &'run Operator<'run>, named: &'run Environment) -> Result<Self, DeploymentError> {
        Ok(Self { operator, named, state: operator.state().await?, period: collection::period(named), now: Timestamp::now() })
    }

    fn before(&self, at: Timestamp, periods: u32) -> Timestamp { at.saturating_sub(self.period.saturating_mul(periods)).unwrap_or(Timestamp::MIN) }

    fn published(&self, process: &Address, release: Uuid) -> Uuid {
        let members = self.state.replicas.get(process).into_iter().flat_map(|replicas| &replicas.members).filter(|(_, member)| member.fits.contains(&release));
        let copies = members.map(|(name, member)| member.container(name)).collect::<BTreeSet<_>>();
        let mut versions = self.state.publication(process).into_iter().flat_map(|publication| &publication.split);
        versions.find(|(_, version)| version.backends.keys().any(|copy| copies.contains(copy.as_str()))).map_or(release, |(revision, _)| revision.id)
    }

    // --- [STATISTICS]

    async fn statistics(
        &self,
        process: &ProcessReference,
        (release, baseline): (Uuid, Option<Uuid>),
        (since, until): (Timestamp, Timestamp),
    ) -> Result<BTreeMap<String, ReleaseStatistics>, DeploymentError> {
        let environment = machine_service(&self.operator.document.backend, self.named.id.name(), None);
        let origin = ServiceIdentity { name: Some(process.app.name().to_string()), process: Some(process.process.to_string()), deployment: Some(release.to_string()), ..environment };
        let address = Address::from(process);
        let places = self.state.replicas.get(&address).into_iter().flat_map(|replicas| replicas.places.keys().chain(replicas.members.values().map(|member| &member.on)));
        let observers = entrances(&self.state, &address).chain(places.filter_map(ComputeTarget::try_as_machine_ref)).collect();
        let filter = ReleaseFilter { baseline: baseline.map(|release| release.to_string()), target: Some(address.to_string()), step: SignedDuration::try_from(self.period).ok() };
        let query = Query { origin, since: Some(since), until: Some(until), ..Query::from(filter) };
        let Answers { pages, unread } = self.operator.ask_stores(self.named, &self.state, &observers, query).await?;
        let read = ReleaseStatistics::joined(pages.into_iter().flat_map(|page| page.records));
        let read = read.into_iter().map(|release| ReleaseStatistics { restarts: if unread.is_empty() { release.restarts } else { BTreeMap::new() }, ..release });
        Ok(read.filter_map(|release| Some((release.deployment.clone()?, release))).collect())
    }

    // --- [PROGRAMS]

    async fn program(&self, process: &ProcessReference, &Compared { stable, candidate, share, since, .. }: &Compared, from: Timestamp) -> Result<Program, DeploymentError> {
        let is_routed = self.state.publication(&process.into()).is_some_and(Publication::is_routed);
        let stable = stable.filter(|_| is_routed).map(|release| self.published(&process.into(), release));
        let begins = self.before(from, PREDECESSOR_PERIODS);
        let visited = stable.filter(|_| f64::from(share) < 1.0);
        let releases = self.statistics(process, (candidate, visited), (begins, self.now)).await?;
        let beside = visited.and_then(|release| served(&releases, release, begins));
        let stable = match stable.filter(|_| beside.is_none()) {
            Some(release) => {
                let opened = self.state.record(&Address::from(&process.app).child(Segment::Release)).and_then(Record::open).map_or(since, |change| change.at.min(since));
                let begins = self.before(opened, PREDECESSOR_PERIODS);
                served(&self.statistics(process, (release, None), (begins, opened)).await?, release, begins)
            }
            None => beside,
        };
        let sample = releases.get(&candidate.to_string()).map_or_default(|release| Sample::since(release, from));
        let runs = self.state.replicas.get(&process.into()).is_some_and(|replicas| replicas.serving().any(|(_, member)| member.fits.contains(&candidate)));
        let candidate = if is_routed || !runs { sample } else { Sample { requests: Requests::Unserved, ..sample } };
        Ok(Program { stable, candidate })
    }

    async fn programs(&self, processes: &[ProcessReference], compared: &Compared, from: Timestamp) -> Result<Vec<Program>, DeploymentError> {
        DeploymentError::collected(each(processes, self.operator.parallel, async |process| self.program(process, compared, from).await).await)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn serving(operator: &Operator<'_>, named: &Environment, app: &Id<{ Kind::App }>, release: Uuid) -> Result<BTreeMap<Address, Sample>, DeploymentError> {
    let reader = Reader::open(operator, named).await?;
    let since = reader.before(reader.now, PREDECESSOR_PERIODS);
    let routed =
        reader.state.published().filter(|(_, publication)| publication.is_routed()).filter_map(|(workload, _)| ProcessReference::try_from(&workload).ok()).filter(|process| process.app == *app);
    let samples = each(routed, operator.parallel, async |process| {
        let (address, now) = (Address::from(&process), reader.now);
        let release = reader.published(&address, release);
        let statistics = reader.statistics(&process, (release, None), (reader.before(since, 1), now)).await?;
        Ok::<_, DeploymentError>((address, served(&statistics, release, since).unwrap_or_default()))
    });
    Ok(DeploymentError::collected(samples.await)?.into_iter().collect())
}

pub(crate) async fn compare(operator: &Operator<'_>, named: &Environment, processes: &[ProcessReference], compared: &Compared, limits: &Limits) -> Result<Verdict, DeploymentError> {
    let reader = Reader::open(operator, named).await?;
    let newest = |periods: u32| compared.since.max(reader.before(reader.now, periods).min(compared.looked.unwrap_or(reader.now)));
    let from = newest(NEWEST_PERIODS);
    let programs = reader.programs(processes, compared, from).await?;
    let needed = limits.needed(&programs.iter().filter_map(|program| program.stable.clone()).collect::<Vec<_>>(), compared.share);
    let programs = match newest(needed.unwrap_or_default().max(NEWEST_PERIODS)) {
        longer if longer < from => reader.programs(processes, compared, longer).await?,
        _ => programs,
    };
    Ok(limits.compare(&programs.iter().map(|program| (program.stable.as_ref(), &program.candidate)).collect::<Vec<_>>()))
}

fn served(statistics: &BTreeMap<String, ReleaseStatistics>, release: Uuid, from: Timestamp) -> Option<Sample> {
    statistics.get(&release.to_string()).filter(|release| !release.periods.is_empty()).map(|release| Sample::since(release, from))
}
