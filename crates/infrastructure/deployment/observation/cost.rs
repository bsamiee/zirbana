use core::fmt;
use core::ops::Range;
use std::collections::BTreeMap;
use std::io;

use futures::future::{OptionFuture, join};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::Origin;
use zirbana_accounts::look_once;
use zirbana_costs::charges::Statement;

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::accounts::{AccountError, BillingScope, Offering};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::report::Outcome;

#[derive(Debug, Serialize)]
pub struct Report<'document> {
    pub at: Timestamp,
    pub backend: &'document Name,
    pub environment: &'document Name,
    pub quotes: Vec<Quote<'document>>,
    pub existing_machines: Vec<&'document Name>,
    pub billing: Option<Billing<'document>>,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Quote<'document> {
    pub machines: Vec<&'document Name>,
    pub account: Option<&'document VariableName>,
    #[serde_as(serialize_as = "Outcome")]
    pub evidence: Result<Option<Offering>, AccountError>,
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
    #[serde_as(serialize_as = "Outcome")]
    pub evidence: Result<Statement, AccountError>,
}

impl Report<'_> {
    #[must_use]
    pub fn partial(&self) -> bool {
        self.quotes.iter().any(|quote| quote.evidence.is_err())
            || self.billing.iter().flat_map(|billing| &billing.accounts).any(|account| account.evidence.as_ref().map_or(true, |statement| !statement.warnings.is_empty()))
    }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}/{} · cost observed {}", self.backend, self.environment, self.at)?;
        self.quotes.iter().try_for_each(|quote| {
            write!(out, "  {} · ", quote.machines.iter().format(", "))?;
            match &quote.evidence {
                Ok(Some(offering)) => {
                    write!(out, "{}", offering.offer.provider)?;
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
                    Ok(statement) => write!(out, "{statement}"),
                    Err(error) => writeln!(out, "billing failed · {}", std::error::Report::new(error)),
                }
            })?;
            billing.unsupported.iter().try_for_each(|machine| writeln!(out, "  {machine} · billing unavailable"))
        })
    }
}

pub async fn read<'document>(run: &Run, document: &'document Document, environment: &Name, host: &Host, billed: Option<Range<Date>>) -> Result<Report<'document>, DeploymentError> {
    let environment = crate::plan::environment(document, environment)?;
    billed.as_ref().filter(|dates| dates.is_empty()).map_or(Ok(()), |_| Err(io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date")))?;
    let Operator { accounts, .. } = Operator::open(run, document, Some(environment), host, Scope::Access).await?;
    let existing_machines = environment.machines.iter().filter(|machine| machine.origin.id().is_some()).map(|machine| machine.id.name()).collect();
    let priced = environment.machines.iter().filter(|machine| !matches!(machine.origin, Origin::Existing(_)));
    let catalog = zirbana::errors::grouped::<_, _, Vec<_>>(priced.map(|machine| (&machine.capacity, [machine.id.name()])));
    let at = Timestamp::now();
    let quotes = stream::iter(catalog)
        .map(async |(capacity, machines)| Quote { machines, account: capacity.credential_scope(), evidence: accounts.offering(capacity, at).await })
        .buffered(run.parallel.get())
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
                Account { scope, environment_machines, evidence: accounts.statement(scope, dates.clone(), at).await }
            })
            .buffered(run.parallel.get())
            .collect()
            .await;
        Billing { dates, accounts, unsupported }
    }));
    let (quotes, billing): (Vec<_>, _) = look_once(join(quotes, billing)).await;
    Ok(Report { at, backend: &document.backend, environment: environment.id.name(), quotes, existing_machines, billing })
}
