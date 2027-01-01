use core::fmt;

use async_trait::async_trait;
use futures::future::OptionFuture;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, ProviderError, Refusal, Resource, Supplier};
use zirbana_costs::charges::Subscription;

use crate::addresses::Address;
use crate::disks::{Disk, Image, Snapshot, check_exclusive};
use crate::health::Report;
use crate::logins::{KeyAuthority, KeyChange, LoginKey};
use crate::machines::{DiskDisposition, Machine, Request};
use crate::offers::Catalog;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Compute: Catalog + Supplier<Machine> {
    fn suppliers(&self) -> Suppliers<'_>;

    async fn health(&self, _: &Observation<Machine>) -> Result<Report, ProviderError> { Ok(Report::default()) }

    // --- [LOGINS]

    async fn key_authority(&self, _: &Observation<Machine>, _: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> { Ok(KeyAuthority::Guest) }

    async fn change_key(&self, machine: &Observation<Machine>, _: KeyChange<'_>) -> Result<(), ProviderError> {
        Err(self.provider().refuse(&machine.identity.id, Refusal::Unsupported("the provider keeps no login keys for it")))
    }

    // --- [PURCHASES]

    async fn orphans(&self, _: &Request<'_>) -> Result<Vec<Orphan>, ProviderError> { Ok(Vec::new()) }

    async fn set_up(&self, machine: &str, _: &Request<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let found = Supplier::<Machine>::find_by_id(self, machine).await?;
        found.map(|_| Operation::default()).ok_or_else(|| self.provider().refuse(machine, Refusal::Absent))
    }
}

impl dyn Compute + '_ {
    pub fn machines(&self) -> &dyn Supplier<Machine> { self }

    pub async fn check_disks(&self, machine: &Observation<Machine>, disposition: DiskDisposition) -> Result<(), ProviderError> {
        OptionFuture::from(self.suppliers().disks.map(|disks| check_exclusive(disks, machine, Some(disposition)))).await.unwrap_or(Ok(()))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Suppliers<'account> {
    pub disks: Option<&'account dyn Supplier<Disk>> = None,
    pub snapshots: Option<&'account dyn Supplier<Snapshot>> = None,
    pub images: Option<&'account dyn Supplier<Image>> = None,
    pub addresses: Option<&'account dyn Supplier<Address>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Orphan {
    pub subscription: Subscription,
    pub machine: Option<String>,
}

impl fmt::Display for Orphan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { subscription, machine } = self;
        write!(out, "subscription {subscription}")?;
        subscription.created_at.iter().try_for_each(|at| write!(out, ", bought at {at}"))?;
        match machine {
            Some(machine) => write!(out, ", with {} {machine}", Machine::KIND),
            None => write!(out, ", with no {} yet", Machine::KIND),
        }
    }
}
