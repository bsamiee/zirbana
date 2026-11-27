use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_catalog::Member;
use zirbana_planner::PlanError;
use zirbana_planner::share::{Acl, Call, Step, Wanted, migrator};
use zirbana_store::Share;
use zirbana_types::{Generated, Name};

use crate::DriverError;

// --- [CONSTANTS] -----------------------------------------------------------------------

const TIMEOUT: Duration = Duration::from_secs(30);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Steps {
    Databases(Vec<Step>),
    Users(Vec<Acl>),
    Buckets(Vec<Call>),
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

    fn port(&self, container: NonZero<u16>) -> Result<u16, DriverError> {
        let loopback = self.record.ports.get(&container).copied().map(NonZero::get);
        loopback.ok_or_else(|| PlanError::Unported { container: self.name.clone(), port: container }.into())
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

pub async fn planned(member: Member, instance: &Name, record: &zirbana_store::Instance, wanted: &[Wanted<'_>]) -> Result<Steps, NEVec<DriverError>> {
    let held = Instance::new(instance, record);
    match member {
        Member::Postgres => postgres::planned(&held, wanted).await.map(Steps::Databases),
        Member::Valkey => valkey::planned(&held, wanted).await.map(Steps::Users),
        Member::Seaweedfs => seaweedfs::planned(&held, wanted).await.map(Steps::Buckets),
        Member::Rustfs | Member::Traefik | Member::Zitadel => Err(DriverError::Unshared { member }.into()),
    }
}

pub async fn carried(instance: &Name, record: &zirbana_store::Instance, steps: &Steps) -> Result<(), NEVec<DriverError>> {
    let held = Instance::new(instance, record);
    match steps {
        Steps::Databases(databases) => postgres::carried(&held, databases).await,
        Steps::Users(users) => valkey::carried(&held, users).await,
        Steps::Buckets(buckets) => seaweedfs::carried(&held, buckets).await,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod postgres;
mod seaweedfs;
mod valkey;
