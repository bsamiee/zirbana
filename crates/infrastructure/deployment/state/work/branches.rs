use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::hosting::HostedService;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, RecordedName};
use zirbana_accounts::ObjectReference;

use super::stored;
use crate::state::copies::{CopiedResource, CopySource};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[stored]
pub struct ArchiveServer {
    pub resource: String,
    pub offering: HostedService,
    pub major: NonZero<u16>,
}

#[stored(schemars::JsonSchema)]
pub struct BranchedArchive {
    pub archive: Uuid,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub database: String,
}

// --- [COPIES]

#[stored(schemars::JsonSchema)]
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
