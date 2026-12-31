use core::fmt;

use async_trait::async_trait;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, ProviderError, Refusal, Resource, Supplier};

use crate::addresses::Address;
use crate::disks::{Disk, Image, Snapshot, check_exclusive};
use crate::health::Report;
use crate::machines::{DiskDisposition, Machine, Request};
use crate::offers::Catalog;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Compute: Catalog + Supplier<Machine> {
    fn suppliers(&self) -> Suppliers<'_>;

    async fn health(&self, _: &Observation<Machine>) -> Result<Report, ProviderError> { Ok(Report::default()) }

    // --- [LOGINS]

    async fn user(&self, _: &Observation<Machine>, _: &str) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn key_authority(&self, _: &Observation<Machine>, _: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> { Ok(KeyAuthority::Guest) }

    async fn change_key(&self, machine: &Observation<Machine>, _: KeyChange<'_>) -> Result<(), ProviderError> {
        Err(self.provider().refuse(&machine.identity.id, Refusal::Unsupported("the provider keeps no login keys for it")))
    }

    // --- [PURCHASES]

    async fn orphans(&self, _: &Request<'_>) -> Result<Vec<Orphan>, ProviderError> { Ok(Vec::new()) }

    async fn set_up(&self, _: &Observation<Machine>, _: &Request<'_>, _: Uuid) -> Result<Operation, ProviderError> { Ok(Operation::default()) }

    async fn cancel(&self, orphan: &Orphan) -> Result<Operation, ProviderError> { Err(self.provider().refuse(&orphan.subscription, Refusal::Unsupported("the provider sells without a subscription"))) }
}

impl dyn Compute + '_ {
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

// --- [KEYS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyAuthority {
    Guest,
    Machine,
    Shared,
}

#[derive(Debug, Clone, Copy)]
pub struct LoginKey<'key> {
    pub user: &'key str,
    pub public: &'key str,
}

#[derive(Debug, Clone, Copy)]
pub enum KeyChange<'key> {
    Authorize(LoginKey<'key>),
    Revoke(LoginKey<'key>),
}

// --- [SUBSCRIPTIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Orphan {
    pub subscription: String,
    pub machine: Option<Observation<Machine>>,
    pub plan: String,
    pub total: Option<Decimal>,
    pub currency: Option<String>,
    pub bought_at: Option<Timestamp>,
}

impl fmt::Display for Orphan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { subscription, machine, plan, total, currency, bought_at } = self;
        match machine {
            Some(machine) => write!(out, "{} {} of subscription {subscription}", Machine::KIND, machine.identity.id),
            None => write!(out, "subscription {subscription}, which has no {} yet", Machine::KIND),
        }?;
        let price = total.map(|total| [Some(total.to_string()), currency.clone()].into_iter().flatten().join(" "));
        write!(out, " ({})", [Some(plan.clone()), price, bought_at.map(|at| format!("bought at {at}"))].iter().flatten().format(", "))
    }
}
