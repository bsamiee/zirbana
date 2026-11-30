use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEVec, nev};
use secrecy::SecretString;
use zirbana_document::{Generated, Member, Name};
use zirbana_planner::PlannerError;
use zirbana_planner::docker::Project;
use zirbana_planner::share::{Acl, Action, Step, Wanted, migrator};
use zirbana_store::Share;

use crate::DriverError;
use crate::docker::Docker;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Procedure {
    Postgres,
    Valkey,
    Seaweedfs,
    Traefik { unlocked: Vec<(Name, String)> },
}

impl TryFrom<Member> for Procedure {
    type Error = DriverError;

    fn try_from(value: Member) -> Result<Self, Self::Error> {
        match value {
            Member::Postgres => Ok(Self::Postgres),
            Member::Valkey => Ok(Self::Valkey),
            Member::Seaweedfs => Ok(Self::Seaweedfs),
            Member::Rustfs | Member::Traefik | Member::Zitadel => Err(DriverError::Unshared { member: value }),
        }
    }
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const TIMEOUT: Duration = Duration::from_secs(30);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Steps {
    Databases(Vec<Step>),
    Users(Vec<Acl>),
    Buckets(Vec<Action>),
    Routers(Option<Vec<u8>>),
}

struct Instance<'record> {
    name: &'record Name,
    record: &'record zirbana_store::Instance,
    secrets: BTreeMap<String, BTreeMap<Generated, &'record SecretString>>,
}

impl<'record> Instance<'record> {
    fn new(name: &'record Name, record: &'record zirbana_store::Instance) -> Self {
        let held = record.shares.iter().flat_map(|(spelling, share)| match share {
            Share::Login { password } => vec![(spelling.clone(), BTreeMap::from([(Generated::Password, password)]))],
            Share::Migrated { password, migrator: owner } =>
                vec![(spelling.clone(), BTreeMap::from([(Generated::Password, password)])), (migrator(spelling), BTreeMap::from([(Generated::Password, owner)]))],
            Share::Key { id, secret } => vec![(spelling.clone(), BTreeMap::from([(Generated::AccessKeyId, id), (Generated::SecretAccessKey, secret)]))],
        });
        Self { name, record, secrets: held.collect() }
    }

    fn port(&self, container: NonZero<u16>) -> Result<NonZero<u16>, DriverError> {
        self.record.ports.get(&container).copied().ok_or_else(|| PlannerError::Plan(zirbana_plan::PlanError::Unported { ports: nev![(self.name.clone(), container)] }).into())
    }

    fn secret(&self, word: Generated) -> Result<&'record SecretString, DriverError> { self.record.secrets.get(&word).ok_or_else(|| DriverError::Unkept { instance: self.name.clone(), word }) }

    fn kept(&self, share: &str, word: Generated) -> Result<&'record SecretString, DriverError> {
        let found = self.secrets.get(share).and_then(|words| words.get(&word)).copied();
        found.ok_or_else(|| DriverError::Keyless { instance: self.name.clone(), share: share.to_owned(), word })
    }

    fn spellings<'shares>(&'shares self, wanted: &[Wanted<'shares>]) -> BTreeSet<&'shares str> {
        iter::chain(wanted.iter().map(|asked| asked.spelling), self.record.shares.keys().map(String::as_str)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn planned(
    procedure: &Procedure,
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_store::Instance,
    wanted: &[Wanted<'_>],
    bound: NonZero<usize>,
) -> Result<Steps, NEVec<DriverError>> {
    let held = Instance::new(instance, record);
    match procedure {
        Procedure::Postgres => postgres::planned(docker, project, &held, wanted, bound).await.map(Steps::Databases),
        Procedure::Valkey => valkey::planned(&held, wanted, bound).await.map(Steps::Users),
        Procedure::Seaweedfs => seaweedfs::planned(&held, wanted, bound).await.map(Steps::Buckets),
        Procedure::Traefik { unlocked } => traefik::planned(docker, project, instance, unlocked).await.map(Steps::Routers),
    }
}

pub async fn carried(docker: &Docker, project: &Project, instance: &Name, record: &zirbana_store::Instance, steps: &Steps) -> Result<(), NEVec<DriverError>> {
    let held = Instance::new(instance, record);
    match steps {
        Steps::Databases(databases) => postgres::carried(docker, project, &held, databases).await,
        Steps::Users(users) => valkey::carried(&held, users).await,
        Steps::Buckets(buckets) => seaweedfs::carried(&held, buckets).await,
        Steps::Routers(routers) => traefik::carried(docker, project, instance, routers.as_deref()).await,
    }
}

fn container(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, DriverError> {
    zirbana_planner::docker::unit(project, instance, unit).map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(NEVec::new(refusal))).into())
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod postgres;
mod seaweedfs;
mod traefik;
mod valkey;
