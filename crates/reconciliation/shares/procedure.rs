use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::nev;
use secrecy::SecretString;
use zirbana_document::postgres::Extension;
use zirbana_document::{Generated, Member, Name, Owner};

use crate::SharesError;
use crate::postgres::{Databases, Row};
use crate::seaweedfs::Action;
use crate::valkey::Acl;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Procedure {
    Postgres,
    Valkey,
    Seaweedfs,
    Traefik { unlocked: Vec<(Name, String)> },
}

impl TryFrom<Member> for Procedure {
    type Error = SharesError;

    fn try_from(value: Member) -> Result<Self, Self::Error> {
        match value {
            Member::Postgres => Ok(Self::Postgres),
            Member::Valkey => Ok(Self::Valkey),
            Member::Seaweedfs => Ok(Self::Seaweedfs),
            Member::Rustfs | Member::Traefik | Member::Zitadel => Err(SharesError::Unshared { member: value }),
        }
    }
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const TIMEOUT: Duration = Duration::from_secs(30);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Wanted<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<Extension>,
    pub folder: Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>,
    pub replicas: usize,
    pub work: &'wanted [Row],
    pub lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Steps {
    Databases(Databases),
    Users(Vec<Acl>),
    Buckets(Vec<Action>),
    Routers(Option<Vec<u8>>),
}

#[derive(Debug)]
pub struct Instance<'record> {
    pub(crate) name: &'record Name,
    ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
    secrets: &'record BTreeMap<Generated, SecretString>,
    pub(crate) credentials: BTreeMap<String, BTreeMap<Generated, &'record SecretString>>,
    held: BTreeSet<&'record str>,
}

impl<'record> Instance<'record> {
    #[must_use]
    pub fn new(
        name: &'record Name,
        ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
        secrets: &'record BTreeMap<Generated, SecretString>,
        credentials: impl IntoIterator<Item = (String, BTreeMap<Generated, &'record SecretString>)>,
        held: impl IntoIterator<Item = &'record str>,
    ) -> Self {
        Self { name, ports, secrets, credentials: credentials.into_iter().collect(), held: held.into_iter().collect() }
    }

    pub(crate) fn port(&self, container: NonZero<u16>) -> Result<NonZero<u16>, SharesError> {
        self.ports.get(&container).copied().ok_or_else(|| SharesError::Unported { ports: nev![(self.name.clone(), container)] })
    }

    pub(crate) fn secret(&self, word: Generated) -> Result<&'record SecretString, SharesError> { self.secrets.get(&word).ok_or_else(|| SharesError::Unkept { instance: self.name.clone(), word }) }

    pub(crate) fn kept(&self, share: &str, word: Generated) -> Result<&'record SecretString, SharesError> {
        let found = self.credentials.get(share).and_then(|words| words.get(&word)).copied();
        found.ok_or_else(|| SharesError::Keyless { instance: self.name.clone(), share: share.to_owned(), word })
    }

    pub(crate) fn spellings<'shares>(&'shares self, wanted: &[Wanted<'shares>]) -> BTreeSet<&'shares str> {
        iter::chain(wanted.iter().map(|asked| asked.spelling), self.held.iter().copied()).collect()
    }
}
