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
use zirbana_document::definition::Document;
use zirbana_document::machine::{ExistingPolicy, Server};
use zirbana_document::names::Name;
use zirbana_vendors::account::Accounts;
use zirbana_vendors::billing::{Bill, Scope};
use zirbana_vendors::capacity::{Offering, observe};
use zirbana_vendors::VendorsError;

use super::Failure;
use crate::DeploymentError;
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
    #[serde_as(serialize_as = "Result<_, ErrorReport>")]
    pub evidence: Result<Option<Offering>, VendorsError>,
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
    pub scope: Scope<'document>,
    pub environment_machines: Vec<&'document Name>,
    #[serde_as(serialize_as = "Result<_, ErrorReport>")]
    pub evidence: Result<Bill, VendorsError>,
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}/{} · cost observed {}", self.backend, self.environment, self.at)?;
        self.quotes.iter().try_for_each(|quote| {
            write!(out, "  {} · ", quote.machines.iter().format(", "))?;
            match &quote.evidence {
                Ok(Some(offering)) => {
                    write!(out, "{}", offering.provider)?;
                    offering.account.iter().try_for_each(|account| write!(out, " ({account})"))?;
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
                    Ok(bill) => write_bill(out, bill),
                    Err(error) => writeln!(out, "billing failed · {}", std::error::Report::new(error)),
                }
            })?;
            billing.unsupported.iter().try_for_each(|machine| writeln!(out, "  {machine} · billing unavailable"))
        })
    }
}

fn write_bill(out: &mut fmt::Formatter<'_>, bill: &Bill) -> fmt::Result {
    let usage = match bill {
        Bill::Aws { account, usage } => {
            writeln!(out, "AWS account {account}")?;
            usage
        }
        Bill::Azure { subscription, usage } => {
            writeln!(out, "Azure subscription {subscription}")?;
            usage
        }
        Bill::Digitalocean { team, balance, usage } => {
            write!(out, "DigitalOcean")?;
            team.iter().try_for_each(|team| write!(out, " team {team}"))?;
            writeln!(out)?;
            balance
                .iter()
                .filter(|balance| balance.account.is_some() || balance.month_to_date.is_some() || balance.month_to_date_usage.is_some() || balance.generated_at.is_some())
                .try_for_each(|balance| {
                    write!(out, "    balance")?;
                    balance.account.iter().try_for_each(|account| write!(out, " · account {account}"))?;
                    balance.month_to_date.iter().try_for_each(|amount| write!(out, " · month-to-date {amount}"))?;
                    balance.month_to_date_usage.iter().try_for_each(|amount| write!(out, " · usage {amount}"))?;
                    balance.generated_at.iter().try_for_each(|at| write!(out, " · {at}"))?;
                    writeln!(out)
                })?;
            usage
        }
        Bill::Google { project, account, enabled, usage } => {
            write!(out, "Google Cloud project {project}")?;
            account.iter().try_for_each(|account| write!(out, " · {account}"))?;
            writeln!(
                out,
                " · {}",
                match enabled {
                    true => "billing enabled",
                    false => "billing disabled",
                }
            )?;
            usage
        }
        Bill::Hostinger { subscriptions, .. } => {
            writeln!(out, "Hostinger · {} subscriptions", subscriptions.len())?;
            return subscriptions.iter().try_for_each(|subscription| {
                write!(out, "    {}", subscription.id)?;
                [subscription.name.as_deref(), subscription.status.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .try_for_each(|part| write!(out, " · {part}"))?;
                subscription.next_billing_at.iter().try_for_each(|at| write!(out, " · next billing {at}"))?;
                subscription.expires_at.iter().try_for_each(|at| write!(out, " · expires {at}"))?;
                subscription.is_auto_renewed.iter().try_for_each(|renew| {
                    write!(
                        out,
                        " · {}",
                        match renew {
                            true => "auto-renew",
                            false => "no auto-renew",
                        }
                    )
                })?;
                writeln!(out)
            });
        }
    };
    usage.charges.iter().try_for_each(|charge| {
        write!(out, "    {} · {} {}", charge.date, charge.amount, charge.currency)?;
        [charge.region.as_deref(), charge.meter.as_deref(), charge.resource.as_deref(), charge.group.as_deref(), charge.estimated.then_some("estimated")]
            .into_iter()
            .flatten()
            .try_for_each(|part| write!(out, " · {part}"))?;
        writeln!(out)
    })?;
    usage.unresolved.iter().try_for_each(|reason| writeln!(out, "    Unknown · {reason}"))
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
    let quotes = stream::iter(catalog).map(async |(capacity, machines)| Quote { machines, evidence: observe(capacity, &accounts, at).await }).buffered(parallel.get()).collect();
    let billing = OptionFuture::from(billed.map(async |dates| {
        let mut requested = BTreeMap::<_, Vec<_>>::new();
        let mut unsupported = Vec::new();
        let machines = environment.machines.iter().map(|machine| (machine.id.name(), &machine.capacity));
        let retiring = environment.retire_machines.iter().map(|retired| (retired.machine.name(), &retired.capacity));
        machines.chain(retiring).for_each(|(name, capacity)| match Scope::of(capacity) {
            Some(scope) => requested.entry(scope).or_default().push(name),
            None => unsupported.push(name),
        });
        let accounts = stream::iter(requested)
            .map(async |(scope, mut environment_machines)| {
                environment_machines.sort_unstable();
                environment_machines.dedup();
                Account { scope, environment_machines, evidence: scope.read(&accounts, dates.clone()).await }
            })
            .buffered(parallel.get())
            .collect()
            .await;
        Billing { dates, accounts, unsupported }
    }));
    let (quotes, billing) = tokio::join!(quotes, billing);
    Ok(Report { at, backend: &document.backend, environment: environment.id.name(), quotes, existing_machines, billing })
}
