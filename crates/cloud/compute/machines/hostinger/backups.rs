use core::num::NonZero;

use futures::TryStreamExt;
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Observation, Operation, ProviderError, Refusal, http::pages};

use super::{Account, PROVIDER, path};
use crate::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Snapshot {
    pub id: NonZero<u64>,
    #[serde(rename(deserialize = "restore_time"))]
    pub restore_seconds: Option<u64>,
    pub created_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Backup {
    pub id: NonZero<u64>,
    pub location: Option<String>,
    #[serde(rename(deserialize = "size"))]
    pub kilobytes: Option<u64>,
    #[serde(rename(deserialize = "restore_time"))]
    pub restore_seconds: Option<u64>,
    pub created_at: Option<Timestamp>,
}

#[derive(Deserialize)]
struct Page {
    data: Vec<Backup>,
    meta: Pagination,
}

#[derive(Deserialize)]
struct Pagination {
    per_page: u64,
    total: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    // --- [SNAPSHOTS]

    pub async fn snapshot(&self, machine: &Observation<Machine>) -> Result<Option<Snapshot>, ProviderError> { self.client.find(path(&machine.identity.id, "snapshot")).await }

    pub async fn take_snapshot(&self, machine: &Observation<Machine>, replaced: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let is_free = self.snapshot(machine).await?.is_none_or(|snapshot| Some(snapshot.id) == replaced);
        is_free.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("a VPS keeps one snapshot. Name the one it holds to replace it")))?;
        self.submit(machine, Method::POST, "snapshot").await
    }

    pub async fn restore_snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.submit(machine, Method::POST, "snapshot/restore").await }

    pub async fn delete_snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.submit(machine, Method::DELETE, "snapshot").await }

    // --- [BACKUPS]

    pub async fn backups(&self, machine: &Observation<Machine>) -> Result<Vec<Backup>, ProviderError> {
        pages(PROVIDER, 1_u64, async |page| {
            let Page { data, meta } = self.client.get(path(&machine.identity.id, "backups"), &[("page", page.to_string().as_str())]).await?;
            Ok((data, Ok((page.saturating_mul(meta.per_page) < meta.total).then(|| page + 1))))
        })
        .try_collect()
        .await
    }

    pub async fn restore_backup(&self, machine: &Observation<Machine>, backup: NonZero<u64>) -> Result<Operation, ProviderError> {
        self.submit(machine, Method::POST, &format!("backups/{backup}/restore")).await
    }

    pub async fn delete_backup(&self, machine: &Observation<Machine>, backup: NonZero<u64>) -> Result<Operation, ProviderError> {
        self.submit(machine, Method::DELETE, &format!("backups/{backup}")).await
    }
}
