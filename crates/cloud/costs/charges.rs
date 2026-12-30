use core::{
    fmt::{self, Debug},
    ops::Range,
};
use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use futures::{StreamExt, future::join_all, stream::BoxStream};
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
#[cfg(feature = "hostinger")]
use zirbana_accounts::hostinger::Subscription;
use zirbana_accounts::{Owner, Provider, ProviderError};

use crate::rates::Currency;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
mod hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Billing: Debug + Send + Sync {
    fn supplier(&self) -> Provider;

    fn entries(&self, period: Range<Date>, at: Timestamp) -> Vec<BoxStream<'_, Result<Entry, ProviderError>>>;

    async fn statement(&self, billing_period: Range<Date>, at: Timestamp) -> Statement {
        let reads = Some(billing_period.clone()).filter(|period| !period.is_empty()).map_or_default(|period| self.entries(period, at));
        let entries = join_all(reads.into_iter().map(StreamExt::collect::<Vec<_>>)).await;
        Statement::new(self.supplier(), billing_period, entries.into_iter().flatten())
    }
}

#[derive(Debug)]
pub enum Entry {
    Account(String),
    Project(ProjectBilling),
    Balance(Balance),
    Charge(Charge),
    #[cfg(feature = "hostinger")]
    Subscription(Subscription),
    Omission(String),
}

// --- [STATEMENTS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    pub provider: Provider,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    #[schemars(description = "Accounts that pay the charges. A Google Cloud project has several after it moved between them.")]
    pub billing_account_ids: BTreeSet<String> = BTreeSet::new(),
    #[schemars(with = "Range<String>")]
    pub billing_period: Range<Date>,
    pub charges: Vec<Charge> = Vec::new(),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub balances: Vec<Balance> = Vec::new(),
    #[cfg(feature = "hostinger")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription> = Vec::new(),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_billing: Option<ProjectBilling> = None,
    #[schemars(description = "What the statement leaves out although it read every amount it can.")]
    pub omissions: BTreeSet<String> = BTreeSet::new(),
    #[schemars(description = "Reads that failed, whose charges can be missing.")]
    pub failures: BTreeSet<String> = BTreeSet::new(),
}

impl Statement {
    #[must_use]
    pub fn new(provider: Provider, billing_period: Range<Date>, entries: impl IntoIterator<Item = Result<Entry, ProviderError>>) -> Self {
        let (entries, failures): (Vec<_>, Vec<_>) = entries.into_iter().partition_result();
        let failures = failures.into_iter().map(|failure| Report::new(failure).to_string()).collect();
        let statement = entries.into_iter().fold(Self { provider, billing_period, failures, .. }, Self::with);
        Self { charges: statement.charges.into_iter().sorted_by_key(|charge| charge.period_start).collect(), ..statement }
    }

    fn with(mut self, entry: Entry) -> Self {
        match entry {
            Entry::Charge(charge) if self.billing_period.contains(&charge.period_start) => self.charges.push(charge),
            Entry::Charge(_) => {}
            Entry::Account(id) => self.billing_account_ids.extend([id]),
            Entry::Project(project) => self.project_billing = Some(project),
            Entry::Balance(balance) => self.balances.push(balance),
            #[cfg(feature = "hostinger")]
            Entry::Subscription(subscription) => self.subscriptions.push(subscription),
            Entry::Omission(part) => self.omissions.extend([part]),
        }
        self
    }
}

impl fmt::Display for Statement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.provider)?;
        self.billing_account_ids.iter().try_for_each(|account| write!(out, " account {account}"))?;
        self.project_billing.iter().try_for_each(|billing| write!(out, " · {billing}"))?;
        writeln!(out)?;
        self.balances.iter().try_for_each(|balance| writeln!(out, "    {balance}"))?;
        #[cfg(feature = "hostinger")]
        self.subscriptions.iter().try_for_each(|subscription| writeln!(out, "    subscription · {}", hostinger::display(subscription)))?;
        self.charges.iter().try_for_each(|charge| writeln!(out, "    {charge}"))?;
        self.omissions.iter().try_for_each(|part| writeln!(out, "    left out · {part}"))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "    not read · {failure}"))
    }
}

// --- [CHARGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
pub enum ChargeCategory {
    Usage,
    Purchase,
    Tax,
    Credit,
    Adjustment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    #[serde(rename = "chargePeriodStart")]
    #[schemars(with = "String")]
    pub period_start: Date,
    #[serde(rename = "chargeCategory")]
    pub category: ChargeCategory = ChargeCategory::Usage,
    #[schemars(with = "String")]
    pub billed_cost: Decimal,
    pub billing_currency: Currency,
    #[serde(rename = "consumedQuantity")]
    #[schemars(with = "Option<String>")]
    pub quantity: Option<Decimal> = None,
    #[serde(rename = "consumedUnit")]
    pub unit: Option<String> = None,
    pub service_name: Option<String> = None,
    pub region_id: Option<String> = None,
    pub sku_id: Option<String> = None,
    pub resource_id: Option<String> = None,
    pub owner: Option<Owner> = None,
    pub resource_group: Option<String> = None,
    pub sub_account_id: Option<String> = None,
    #[serde(rename = "chargeDescription")]
    pub description: Option<String> = None,
    #[serde(default)]
    pub estimated: bool = false,
}

impl fmt::Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · {} {} · {}", self.period_start, self.billed_cost, self.billing_currency, self.category)?;
        let parts = [&self.region_id, &self.service_name, &self.sku_id, &self.resource_id, &self.resource_group, &self.sub_account_id, &self.description];
        parts.into_iter().flatten().try_for_each(|part| write!(out, " · {part}"))?;
        self.owner.iter().try_for_each(|owner| write!(out, " · {owner}"))?;
        out.write_str(if self.estimated { " · estimated" } else { "" })
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("balance · {name} {amount} {billing_currency} · reported {reported}")]
pub struct Balance {
    pub name: &'static str,
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub billing_currency: Currency,
    #[schemars(with = "String")]
    pub reported: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("project {project_id} · billing {}", if *billing_enabled { "enabled" } else { "disabled" })]
pub struct ProjectBilling {
    pub project_id: String,
    pub billing_enabled: bool,
}
