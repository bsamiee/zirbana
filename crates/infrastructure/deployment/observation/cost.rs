use core::fmt;
use core::num::NonZero;
use core::ops::Range;
use std::collections::BTreeSet;
use std::io;

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Capacity;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_costs::charges::Statement;
use zirbana_costs::prices::Price;
use zirbana_managed_databases::offers::Offer;
use zirbana_placement::services::ServicePlacement;

use crate::DeploymentError;
use crate::accounts::compute::sized_disks;
use crate::accounts::credentials::Secret;
use crate::accounts::{AccountError, Accounts, BillingScope, Offering};
use crate::host::{Host, Run};
use crate::inventory::each;
use crate::operator::Operator;
use crate::report::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Report<'document> {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub backend: &'document Name,
    pub environment: &'document Name,
    pub machines: Vec<Quote<Offering>>,
    pub disks: Vec<Quote<Price>>,
    pub databases: Vec<Quote<Offer>>,
    pub unpriced: BTreeSet<Address>,
    pub unrecorded: BTreeSet<Address>,
    pub existing: BTreeSet<Address>,
    pub billing: Option<Billing<'document>>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(bound(serialize = "Listed: Serialize"))]
pub struct Quote<Listed> {
    pub resources: BTreeSet<Address>,
    pub product: String,
    pub account: Option<VariableName>,
    #[serde_as(serialize_as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<Listed>")]
    pub evidence: Result<Listed, AccountError>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Billing<'document> {
    #[schemars(with = "Range<String>")]
    pub dates: Range<Date>,
    pub accounts: Vec<Account<'document>>,
    pub unread: BTreeSet<Name>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Account<'document> {
    pub scope: BillingScope<'document>,
    pub environment_machines: BTreeSet<&'document Name>,
    #[serde_as(serialize_as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<Statement>")]
    pub evidence: Result<Statement, AccountError>,
}

impl Report<'_> {
    #[must_use]
    pub fn is_partial(&self) -> bool {
        !self.unpriced.is_empty()
            || self.machines.iter().any(|quote| quote.evidence.as_ref().map_or(true, |offering| offering.offer.prices.is_empty() || !offering.offer.price_warnings.is_empty()))
            || self.disks.iter().any(|quote| quote.evidence.is_err())
            || self.databases.iter().any(|quote| quote.evidence.as_ref().map_or(true, |offer| offer.prices.is_empty() || !offer.price_warnings.is_empty()))
            || self
                .billing
                .as_ref()
                .is_some_and(|billing| !billing.unread.is_empty() || billing.accounts.iter().any(|account| account.evidence.as_ref().map_or(true, |statement| !statement.warnings.is_empty())))
    }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}/{} · catalog prices of the declared sizes at {}", self.backend, self.environment, self.at)?;
        self.machines.iter().try_for_each(|quote| writeln!(out, "  {quote}"))?;
        self.disks.iter().try_for_each(|quote| writeln!(out, "  {quote}"))?;
        self.databases.iter().try_for_each(|quote| writeln!(out, "  {quote}"))?;
        [(&self.unpriced, "price unknown"), (&self.unrecorded, "not created yet"), (&self.existing, "existing, managed elsewhere")]
            .into_iter()
            .filter(|(resources, _)| !resources.is_empty())
            .try_for_each(|(resources, standing)| writeln!(out, "  {} · {standing}", resources.iter().format(", ")))?;
        self.billing.iter().try_for_each(|billing| write!(out, "{billing}"))
    }
}

impl<Listed> Quote<Listed> {
    fn new(resources: BTreeSet<Address>, product: &impl fmt::Display, account: Option<&VariableName>, answer: Result<Option<Listed>, AccountError>) -> Option<Self> {
        Some(Self { resources, product: product.to_string(), account: account.cloned(), evidence: answer.transpose()? })
    }
}

impl<Listed: fmt::Display> fmt::Display for Quote<Listed> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · {}", self.resources.iter().format(", "), self.product)?;
        self.account.iter().try_for_each(|account| write!(out, " ({account})"))?;
        match &self.evidence {
            Ok(listed) => write!(out, " · {listed}"),
            Err(error) => write!(out, " · quote failed · {}", std::error::Report::new(error)),
        }
    }
}

impl fmt::Display for Billing<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Billing of the accounts that hold machines, from {} until {} exclusive", self.dates.start, self.dates.end)?;
        self.accounts.iter().try_for_each(|account| {
            write!(out, "  {} · ", account.environment_machines.iter().format(", "))?;
            match &account.evidence {
                Ok(statement) => write!(out, "{statement}"),
                Err(error) => writeln!(out, "billing failed · {}", std::error::Report::new(error)),
            }
        })?;
        self.unread.iter().try_for_each(|machine| writeln!(out, "  {machine} · billing unavailable"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read<'document>(run: &Run, document: &'document Document, environment: &Name, host: &Host, billed: Option<Range<Date>>) -> Result<Report<'document>, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let is_ordered = billed.as_ref().is_none_or(|dates| !dates.is_empty());
    is_ordered.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date"))?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let (standing, at) = (state.declaration(named), Timestamp::now());
    let placed = crate::plan::placement(document, named, &state.native())?;
    let hosted = placed.resources.instances.iter().filter_map(|instance| Some((instance, instance.placed.provider()?)));
    let priced = standing.machines.iter().filter(|machine| !matches!(machine.origin, Origin::Existing(_)));
    let capacities = grouped::<_, _, BTreeSet<_>>(priced.clone().map(|machine| (&machine.capacity, [Address::from(&machine.id)])));
    let boots = priced.filter_map(|machine| Some((machine, machine.boot.as_ref()?)));
    let statements = billed.is_some() && billing_scopes(named).next().is_some();
    let disk_capacities = sized_disks(&standing).map(|(_, _, capacity)| capacity);
    let needs_account = statements
        || capacities.keys().copied().chain(disk_capacities).any(|capacity| Secret::of_capacity(capacity, None).is_some())
        || hosted.clone().any(|(_, service)| service.terms().size.is_some());
    let access = needs_account.then(|| run.bounded(async || operator.supplier_accounts().await));
    let accounts = OptionFuture::from(access).await.transpose()?.unwrap_or(&operator.accounts);
    let (machines, disks, boots, databases, billing) = tokio::join!(
        each(capacities, run.parallel, async |(capacity, resources)| Quote::new(resources, capacity, capacity.credential_scope(), accounts.offering(capacity, at).await)),
        accounts.disk_prices(&standing, at, run.parallel),
        each(boots, run.parallel, async |(machine, boot)| {
            let address = Address::from(&machine.id);
            let kind = boot.kind.iter().format_with("", |kind, write| write(&format_args!(" {}", kind.name)));
            let evidence = accounts
                .boot_price(&machine.capacity, boot, at)
                .await
                .and_then(|price| price.ok_or_else(|| AccountError::Unavailable { target: format!("the boot disk of {address}"), missing: "a catalog price" }));
            Quote { resources: BTreeSet::from([address]), product: format!("boot disk {}{kind}", boot.size), account: machine.capacity.credential_scope().cloned(), evidence }
        }),
        each(hosted.clone(), run.parallel, async |(instance, service)| {
            let answer = accounts.database_offer(service, instance.placed.major, at).await;
            Quote::new(BTreeSet::from([instance.address()]), service, service.terms().credential, answer)
        }),
        OptionFuture::from(billed.map(|dates| bill(accounts, named, &standing, dates, at, run.parallel))),
    );
    let (machines, databases) = (machines.into_iter().flatten().collect::<Vec<_>>(), databases.into_iter().flatten().collect::<Vec<_>>());
    let disks = disks.into_iter().filter_map(|(disk, price)| {
        let product = disk.size.iter().map(ToString::to_string).chain(disk.kind.iter().map(|kind| kind.name.to_string())).join(" ");
        Quote::new([Address::from(&disk.id)].into(), &product, disk.credential.as_ref(), price)
    });
    let disks = disks.collect::<Vec<_>>();
    let (existing, managed): (BTreeSet<_>, Vec<_>) = supplied(&standing).partition_map(|(address, origin)| match origin {
        Origin::Existing(_) => Either::Left(address),
        Origin::Create | Origin::Adopt(_) => Either::Right(address),
    });
    let stated = managed.into_iter().chain(hosted.map(|(instance, _)| instance.address())).collect::<BTreeSet<_>>();
    let owned = state.standing().map(|address| Ok::<_, DeploymentError>(state.held(address)?.and_then(|held| held.owner).map(|_| address.clone())));
    let owned = owned.filter_map(Result::transpose).collect::<Result<BTreeSet<_>, _>>()?;
    let quoted = machines.iter().map(|quote| &quote.resources).chain(disks.iter().map(|quote| &quote.resources)).chain(databases.iter().map(|quote| &quote.resources)).flatten().collect::<Vec<_>>();
    let is_unpriced = |address: &&Address| is_metered(address) && !quoted.iter().any(|whole| whole.contains(address));
    let unpriced = stated.iter().chain(&owned).filter(is_unpriced).cloned().collect();
    let unrecorded = stated.iter().filter(|address| !state.standing().any(|held| address.contains(held))).cloned().collect();
    Ok(Report { at, backend: &document.backend, environment: named.id.name(), machines, disks: disks.into_iter().chain(boots).collect(), databases, unpriced, unrecorded, existing, billing })
}

fn supplied(environment: &Environment) -> impl Iterator<Item = (Address, &Origin)> {
    let gateways = environment.networks.iter().flat_map(|network| {
        let gateway = move |cidr| Address::from(&network.id).child(Segment::Subnet(cidr)).child(Segment::Gateway);
        network.subnets.iter().filter_map(move |subnet| Some((gateway(subnet.cidr), &subnet.nat.as_ref()?.origin)))
    });
    let machines = environment.machines.iter().map(|machine| (Address::from(&machine.id), &machine.origin));
    machines.chain(environment.assets().map(|asset| (asset.address(), asset.origin()))).chain(gateways)
}

fn is_metered(address: &Address) -> bool { !matches!(address.kind(), Kind::Network | Kind::Subnet | Kind::RouteTable | Kind::Forwarding | Kind::Ingress | Kind::Attachment | Kind::Route) }

fn billing_scopes(named: &Environment) -> impl Iterator<Item = (BillingScope<'_>, [&Name; 1])> {
    let machines = named.machines.iter().map(|machine| (&machine.id, &machine.capacity));
    let machines = machines.chain(named.retire_machines.iter().map(|retired| (&retired.machine, &retired.capacity)));
    machines.filter_map(move |(machine, capacity)| Some((BillingScope::of(capacity, named)?, [machine.name()])))
}

async fn bill<'document>(accounts: &Accounts, named: &'document Environment, standing: &Environment, dates: Range<Date>, at: Timestamp, bound: NonZero<usize>) -> Billing<'document> {
    let asked = grouped::<_, _, BTreeSet<_>>(billing_scopes(named));
    let is_unread = |capacity: &Capacity| BillingScope::of(capacity, named).is_none_or(|scope| !asked.contains_key(&scope));
    let unread = standing.machines.iter().filter(|machine| is_unread(&machine.capacity)).map(|machine| machine.id.name());
    let unread = unread.chain(named.retire_machines.iter().filter(|retired| is_unread(&retired.capacity)).map(|retired| retired.machine.name())).cloned().collect();
    let statements = each(asked, bound, async |(scope, environment_machines)| Account { scope, environment_machines, evidence: accounts.statement(scope, dates.clone(), at).await }).await;
    Billing { dates, accounts: statements, unread }
}
