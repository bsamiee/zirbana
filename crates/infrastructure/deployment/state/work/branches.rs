use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, RecordedName};
use zirbana_accounts::ObjectReference;
use zirbana_provisioning::procedure::{Cause, Undo};

use super::servers::HostedServer;
use super::{Resource, Rewrite, Staged};
use crate::state::Snapshot;
use crate::state::copies::{CopiedResource, CopySource};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveServer {
    pub resource: String,
    pub offering: HostedService,
    pub major: NonZero<u16>,
    pub branch: Option<ArchiveBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveBranch {
    pub root: ObjectReference,
    pub instance: RecordedName,
    pub archives: BTreeMap<Address, BranchedArchive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchedArchive {
    pub archive: Uuid,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub database: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum BranchStage {
    Ordering,
    Loading(ObjectReference),
    Removing { branch: Option<ObjectReference>, reason: String },
}

impl BranchStage {
    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        let reason = match cause {
            Cause::Failed(failure) => Report::new(failure).to_string(),
            Cause::Withdrawn(withdrawal) => withdrawal.to_string(),
        };
        Undo::Stage(match self {
            Self::Ordering => Self::Removing { branch: None, reason },
            Self::Loading(branch) => Self::Removing { branch: Some(branch), reason },
            removing @ Self::Removing { .. } => removing,
        })
    }
}

impl Staged for BranchStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [COPIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerBranch {
    pub environment: RecordedName,
    pub offering: HostedService,
    pub major: NonZero<u16>,
    pub archive: ObjectReference,
    pub archives: BTreeMap<Address, BranchedArchive>,
    #[schemars(with = "String")]
    pub expires: Timestamp,
    pub longest: Option<Duration>,
}

impl ServerBranch {
    pub(crate) fn expires_at(&self, now: Timestamp) -> Timestamp {
        let last = self.longest.and_then(|longest| now.checked_add(core::time::Duration::from(longest)).ok());
        last.map_or(self.expires, |last| last.min(self.expires))
    }

    pub(crate) fn copies(&self) -> impl Iterator<Item = (&Address, CopiedResource)> {
        self.archives.iter().map(|(owner, BranchedArchive { archive, captured, .. })| {
            let source = CopySource::Branch { name: self.environment.clone(), archive: *archive, server: self.archive.identity.id.clone() };
            (owner, CopiedResource { source, captured: *captured, cleared: None })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn archive_servers(&self) -> impl Iterator<Item = (&Address, &ArchiveServer)> {
        self.records.iter().filter_map(|(address, record)| Some((address, record.live().find_map(|request| ArchiveServer::work(&request.work))?)))
    }

    pub(crate) fn archive_branches(&self) -> impl Iterator<Item = (&Address, &ArchiveServer, &ArchiveBranch, &ObjectReference)> {
        self.archive_servers().filter_map(|(address, server)| Some((address, server, server.branch.as_ref()?, self.object(address)?)))
    }

    pub(crate) fn branched_copies(&self) -> BTreeMap<Address, CopiedResource> {
        let servers = self.records.values().filter_map(|record| record.live().find_map(|request| HostedServer::work(&request.work)));
        servers.filter_map(|server| server.branch.as_ref()).flat_map(ServerBranch::copies).map(|(owner, copied)| (owner.clone(), copied)).collect()
    }
}
