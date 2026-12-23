use core::error::Error;
use core::fmt;
use core::num::NonZero;
use core::ops::Range;
use std::collections::BTreeMap;
use std::io;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Serialize, Serializer};
use serde_with::{SerializeAs, serde_as};
use zirbana::machine::{ExistingPolicy, Server};
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana_compute::offers::Offer;
use zirbana_costs::charges::{Details, Statement};

use super::Failure;
use crate::DeploymentError;
use crate::accounts::{AccountError, Accounts, BillingScope};
use crate::host::Host;
use crate::inventory::access_inputs;
use crate::plan::Target;

#[derive(Debug, Serialize)]
pub struct Report<'document> {
    pub at: Timestamp,
    pub backend: &'document Name,
    pub environment: &'document Name,
    pub quotes: Vec<Quote<'document>>,
    pub existing_machines: Vec<&'document Name>,
    pub billing: Option<Billing<'document>>,
}

struct ErrorReport;

impl<E: Error> SerializeAs<E> for ErrorReport {
    fn serialize_as<S: Serializer>(error: &E, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&std::error::Report::new(error)) }
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Quote<'document> {
    pub machines: Vec<&'document Name>,
    pub account: Option<&'document VariableName>,
    #[serde_as(serialize_as = "Result<_, ErrorReport>")]
    pub evidence: Result<Option<Offer>, AccountError>,
}

#[derive(Debug, Serialize)]
pub struct Billing<'document> {
    pub dates: Range<Date>,
    pub accounts: Vec<Account<'document>>,
    pub unsupported: Vec<&'document Name>,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Account<'document> {
    pub scope: BillingScope<'document>,
    pub environment_machines: Vec<&'document Name>,
    #[serde_as(serialize_as = "Result<_, ErrorReport>")]
    pub evidence: Result<Statement, AccountError>,
}

impl Report<'_> {
    #[must_use]
    pub fn partial(&self) -> bool { self.quotes.iter().any(|quote| quote.evidence.is_err()) || self.billing.iter().flat_map(|billing| &billing.accounts).any(|account| account.evidence.is_err()) }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}/{} · cost observed {}", self.backend, self.environment, self.at)?;
        self.quotes.iter().try_for_each(|quote| {
            write!(out, "  {} · ", quote.machines.iter().format(", "))?;
            match &quote.evidence {
                Ok(Some(offering)) => {
                    write!(out, "{}", offering.provider)?;
                    quote.account.iter().try_for_each(|account| write!(out, " ({account})"))?;
                    writeln!(out, " · {offering}")
                }
                Ok(None) => writeln!(out, "no catalog quote"),
                Err(error) => writeln!(out, "quote failed · {}", std::error::Report::new(error)),
            }
        })?;
        self.existing_machines.iter().try_for_each(|machine| writeln!(out, "  {machine} · existing machine"))?;
        self.billing.iter().try_for_each(|billing| {
            writeln!(out, "Billing from {} until {} exclusive", billing.dates.start, billing.dates.end)?;
            billing.accounts.iter().try_for_each(|account| {
                write!(out, "  {} · ", account.environment_machines.iter().format(", "))?;
                match &account.evidence {
                    Ok(statement) => write_statement(out, statement),
                    Err(error) => writeln!(out, "billing failed · {}", std::error::Report::new(error)),
                }
            })?;
            billing.unsupported.iter().try_for_each(|machine| writeln!(out, "  {machine} · billing unavailable"))
        })
    }
}

fn write_statement(out: &mut fmt::Formatter<'_>, statement: &Statement) -> fmt::Result {
    write!(out, "{}", statement.provider)?;
    statement.billing_account_id.iter().try_for_each(|account| write!(out, " account {account}"))?;
    match &statement.details {
        Some(Details::Balance(balance)) => {
            writeln!(out)?;
            let amounts = [("account", balance.account), ("month-to-date", balance.month_to_date), ("usage", balance.month_to_date_usage)];
            amounts.into_iter().filter_map(|(name, amount)| Some((name, amount?))).try_for_each(|(name, amount)| writeln!(out, "    balance · {name} {amount}"))?;
            balance.generated_at.iter().try_for_each(|at| writeln!(out, "    balance · reported {at}"))
        }
        Some(Details::ProjectBilling(billing)) => writeln!(out, " · project {} · billing {}", billing.project, if billing.enabled { "enabled" } else { "disabled" }),
        Some(Details::Subscriptions(subscriptions)) => {
            writeln!(out, " · {} subscriptions", subscriptions.len())?;
            subscriptions.iter().try_for_each(|subscription| {
                write!(out, "    {}", subscription.id)?;
                [subscription.name.as_deref(), subscription.status.as_deref()].into_iter().flatten().filter(|part| !part.is_empty()).try_for_each(|part| write!(out, " · {part}"))?;
                subscription.next_billing_at.iter().try_for_each(|at| write!(out, " · next billing {at}"))?;
                subscription.expires_at.iter().try_for_each(|at| write!(out, " · expires {at}"))?;
                subscription.is_auto_renewed.iter().try_for_each(|renews| write!(out, " · {}", if *renews { "auto-renew" } else { "no auto-renew" }))?;
                writeln!(out)
            })
        }
        Some(_) | None => writeln!(out),
    }?;
    statement.charges.iter().try_for_each(|charge| {
        write!(out, "    {} · {} {}", charge.period_start, charge.billed_cost, charge.billing_currency)?;
        [charge.region_id.as_deref(), charge.service_name.as_deref(), charge.sku_id.as_deref(), charge.resource_id.as_deref(), charge.description.as_deref(), charge.estimated.then_some("estimated")]
            .into_iter()
            .flatten()
            .try_for_each(|part| write!(out, " · {part}"))?;
        writeln!(out)
    })?;
    statement.warnings.iter().try_for_each(|warning| writeln!(out, "    Unknown · {warning}"))
}

pub async fn read<'document>(document: &'document Document, target: &Target, host: &Host, parallel: NonZero<usize>, billed: Option<Range<Date>>) -> Result<Report<'document>, DeploymentError> {
    let environment = target.environment(document)?.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, Failure::Environment))?;
    billed.as_ref().filter(|dates| dates.is_empty()).map_or(Ok(()), |_| Err(io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date")))?;
    let (held, native) = access_inputs(document, environment, host).await;
    let accounts = Accounts::new(&held.names, native);
    let mut existing_machines = Vec::new();
    let mut catalog = BTreeMap::<_, Vec<_>>::new();
    environment.machines.iter().for_each(|machine| match &machine.server {
        Some(Server::Existing { policy: ExistingPolicy::Observe | ExistingPolicy::Adopt, .. }) => existing_machines.push(machine.id.name()),
        Some(Server::Existing { policy: ExistingPolicy::Resize, .. }) => {
            existing_machines.push(machine.id.name());
            catalog.entry(&machine.capacity).or_default().push(machine.id.name());
        }
        _ => catalog.entry(&machine.capacity).or_default().push(machine.id.name()),
    });
    let at = Timestamp::now();
    let quotes = stream::iter(catalog)
        .map(async |(capacity, machines)| Quote { machines, account: capacity.credential_scope(), evidence: accounts.offer(capacity, at).await })
        .buffered(parallel.get())
        .collect();
    let billing = OptionFuture::from(billed.map(async |dates| {
        let mut requested = BTreeMap::<_, Vec<_>>::new();
        let mut unsupported = Vec::new();
        let machines = environment.machines.iter().map(|machine| (machine.id.name(), &machine.capacity));
        let retiring = environment.retire_machines.iter().map(|retired| (retired.machine.name(), &retired.capacity));
        machines.chain(retiring).for_each(|(name, capacity)| match BillingScope::of(capacity) {
            Some(scope) => requested.entry(scope).or_default().push(name),
            None => unsupported.push(name),
        });
        let accounts = stream::iter(requested)
            .map(async |(scope, mut environment_machines)| {
                environment_machines.sort_unstable();
                environment_machines.dedup();
                Account { scope, environment_machines, evidence: accounts.statement(scope, dates.clone()).await }
            })
            .buffered(parallel.get())
            .collect()
            .await;
        Billing { dates, accounts, unsupported }
    }));
    let (quotes, billing) = tokio::join!(quotes, billing);
    Ok(Report { at, backend: &document.backend, environment: environment.id.name(), quotes, existing_machines, billing })
}
