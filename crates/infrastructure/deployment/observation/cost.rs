use core::fmt;
use core::iter;
use core::num::NonZero;
use core::ops::Range;
use std::collections::BTreeSet;
use std::io;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_compute::offers::Offering;
use zirbana_costs::charges::Statement;
use zirbana_costs::prices::Estimate;
use zirbana_managed_databases::offers::Offer;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, ServicePlacement};

use crate::DeploymentError;
use crate::accounts::compute::site;
use crate::accounts::credentials::Secret;
use crate::accounts::{AccountError, Accounts, BillingScope};
use crate::changes::is_free;
use crate::definition::target;
use crate::errors::Outcome;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::inventory::each;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Report<'document> {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub backend: &'document Name,
    pub environment: &'document Name,
    pub quotes: Vec<Quote>,
    pub unpriced: BTreeSet<Address>,
    pub unrecorded: BTreeSet<Address>,
    pub existing: BTreeSet<Address>,
    pub billing: Option<Billing<'document>>,
}

impl Report<'_> {
    #[must_use]
    pub fn is_partial(&self) -> bool { !self.unpriced.is_empty() || !self.quotes.iter().all(Quote::is_complete) || !self.billing.iter().all(Billing::is_complete) }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}/{} · catalog prices of the declared sizes at {}", self.backend, self.environment, self.at)?;
        self.quotes.iter().try_for_each(|quote| writeln!(out, "  {quote}"))?;
        [(&self.unpriced, "price unknown"), (&self.unrecorded, "not created yet"), (&self.existing, "existing, managed elsewhere")]
            .into_iter()
            .filter(|(resources, _)| !resources.is_empty())
            .try_for_each(|(resources, standing)| writeln!(out, "  {} · {standing}", resources.iter().format(", ")))?;
        self.billing.iter().try_for_each(|billing| write!(out, "{billing}"))
    }
}

// --- [QUOTES]

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Quote {
    pub resources: BTreeSet<Address>,
    pub product: String,
    pub account: Option<VariableName>,
    #[serde_as(serialize_as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<Listing>")]
    pub evidence: Result<Listing, AccountError>,
}

#[derive(Debug, Serialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Listing {
    Machine(Offering),
    Asset(Estimate),
    Database(Offer),
}

impl Listing {
    const fn estimate(&self) -> &Estimate {
        match self {
            Self::Machine(offering) => &offering.offer.estimate,
            Self::Asset(estimate) => estimate,
            Self::Database(offer) => &offer.estimate,
        }
    }
}

impl Quote {
    fn new<L>(resources: BTreeSet<Address>, product: impl fmt::Display, account: Option<&VariableName>, answer: Result<Option<L>, AccountError>) -> Option<Self>
    where Listing: From<L> {
        answer.transpose().map(|answer| Self { resources, product: product.to_string(), account: account.cloned(), evidence: answer.map(Listing::from) })
    }

    fn is_complete(&self) -> bool { self.evidence.as_ref().is_ok_and(|listing| listing.estimate().is_complete()) }
}

impl fmt::Display for Quote {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · {}", self.resources.iter().format(", "), self.product)?;
        self.account.iter().try_for_each(|account| write!(out, " ({account})"))?;
        match &self.evidence {
            Ok(listing) => write!(out, " · {listing}"),
            Err(error) => write!(out, " · quote failed · {}", std::error::Report::new(error)),
        }
    }
}

// --- [BILLING]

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

impl Billing<'_> {
    fn is_complete(&self) -> bool { self.unread.is_empty() && self.accounts.iter().all(|account| account.evidence.as_ref().is_ok_and(|statement| statement.warnings.is_empty())) }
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

// --- [PRICING]

#[derive(Clone, Copy)]
struct Pricing<'run> {
    accounts: &'run Accounts,
    standing: &'run Environment,
    at: Timestamp,
    parallel: NonZero<usize>,
}

impl Pricing<'_> {
    async fn machines(self) -> Vec<Option<Quote>> {
        let capacities = grouped::<_, _, BTreeSet<_>>(ordered(self.standing).map(|machine| (&machine.capacity, [Address::from(&machine.id)])));
        each(capacities, self.parallel, async |(capacity, resources)| Quote::new(resources, capacity, capacity.credential_scope(), self.accounts.offering(capacity, self.at).await)).await
    }

    async fn boot_disks(self) -> Vec<Option<Quote>> {
        let quotes = each(ordered(self.standing), self.parallel, async |Machine { id, capacity, boot, .. }| {
            let price = self.accounts.boot_price(capacity, boot.as_ref(), self.at).await;
            let stated = boot.iter().flat_map(|boot| iter::once(boot.size.to_string()).chain(boot.kind.iter().map(|kind| kind.name.to_string())));
            let product = iter::once("boot disk".to_owned()).chain(stated).join(" ");
            let is_told = boot.is_none() && price.is_err();
            Quote::new(BTreeSet::from([Address::from(id)]), product, capacity.credential_scope(), price).filter(|_| !is_told)
        });
        quotes.await
    }

    async fn assets(self) -> Vec<Option<Quote>> {
        let quotes = each(self.standing.assets(), self.parallel, async |asset| {
            let product = match asset {
                Asset::Disk(disk) => disk.size.iter().map(ToString::to_string).chain(disk.kind.iter().map(|kind| kind.name.to_string())).join(" "),
                Asset::Address(address) => format!("{} address", address.family),
                Asset::Snapshot(_) | Asset::Image(_) => asset.address().kind().to_string(),
            };
            let account = site(asset, self.standing).and_then(|(_, credential)| credential);
            Quote::new(BTreeSet::from([asset.address()]), product, account, self.accounts.asset_price(asset, self.standing, self.at).await)
        });
        quotes.await
    }

    async fn databases(self, placed: &Intent) -> Vec<Option<Quote>> {
        let hosted = placed.resources.instances.iter().filter_map(|instance| Some((instance, instance.placed.provider()?)));
        let quotes = each(hosted, self.parallel, async |(instance, service)| {
            let offer = self.accounts.database_offer(service, instance.placed.major, self.at).await;
            Quote::new(BTreeSet::from([instance.address()]), service, service.terms().credential, offer)
        });
        quotes.await
    }

    async fn billing(self, named: &Environment, dates: Range<Date>) -> Billing<'_> {
        let asked = grouped::<_, _, BTreeSet<_>>(billing_scopes(named));
        let machines = self.standing.machines.iter().map(|machine| (&machine.id, &machine.capacity));
        let held = machines.chain(named.retire_machines.iter().map(|retired| (&retired.machine, &retired.capacity)));
        let unread = held.filter(|(_, capacity)| BillingScope::of(capacity, named).is_none_or(|scope| !asked.contains_key(&scope))).map(|(machine, _)| machine.name().clone()).collect();
        let statements = each(asked, self.parallel, async |(scope, environment_machines)| {
            let evidence = self.accounts.statement(&scope, dates.clone(), self.at).await;
            Account { scope, environment_machines, evidence }
        });
        let accounts = statements.await;
        Billing { dates, accounts, unread }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read<'document>(run: &Run, document: &'document Document, environment: &Name, host: &Host, billed: Option<Range<Date>>) -> Result<Report<'document>, DeploymentError> {
    let named = target::environment(document, environment)?;
    let is_ordered = billed.as_ref().is_none_or(|dates| !dates.is_empty());
    is_ordered.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date"))?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let (standing, at) = (state.declaration(named), Timestamp::now());
    let placed = target::placement(document, named, &state.native())?;
    let is_billed = billed.is_some() && billing_scopes(named).next().is_some();
    let logins = OptionFuture::from((is_billed || needs_login(&standing, &placed)).then(|| run.bounded(async || operator.supplier_accounts().await)));
    let pricing = Pricing { accounts: logins.await.transpose()?.unwrap_or(&operator.accounts), standing: &standing, at, parallel: run.parallel };
    let billing = OptionFuture::from(billed.map(|dates| pricing.billing(named, dates)));
    let (machines, boots, assets, databases, billing) =
        tokio::join!(Box::pin(pricing.machines()), Box::pin(pricing.boot_disks()), Box::pin(pricing.assets()), Box::pin(pricing.databases(&placed)), Box::pin(billing));
    let quotes = chain!(machines, boots, assets, databases).flatten().collect::<Vec<_>>();

    let (existing, managed): (BTreeSet<_>, Vec<_>) = supplied(&standing).partition_map(|(address, origin)| match origin {
        Origin::Existing(_) => Either::Left(address),
        Origin::Create | Origin::Adopt(_) => Either::Right(address),
    });
    let hosted = placed.resources.instances.iter().filter(|instance| instance.placed.provider().is_some()).map(Instance::address);
    let stated = managed.into_iter().chain(hosted).collect::<BTreeSet<_>>();
    let owned = state.standing().filter_map(|address| state.held(address).map(|held| held?.owner.map(|_| address)).transpose());
    let quoted = quotes.iter().flat_map(|quote| &quote.resources).collect::<BTreeSet<_>>();
    let is_unpriced = |address: &&Address| !is_free(address) && !quoted.contains(*address);
    let unpriced = stated.iter().map(Ok).chain(owned).filter_ok(is_unpriced).map_ok(Clone::clone).collect::<Result<_, _>>()?;
    let unrecorded = stated.iter().filter(|address| !state.standing().any(|held| address.contains(held))).cloned().collect();
    Ok(Report { at, backend: &document.backend, environment: named.id.name(), quotes, unpriced, unrecorded, existing, billing })
}

// --- [RESOURCES]

fn ordered(environment: &Environment) -> impl Iterator<Item = &Machine> { environment.machines.iter().filter(|machine| !matches!(machine.origin, Origin::Existing(_))) }

fn supplied(environment: &Environment) -> impl Iterator<Item = (Address, &Origin)> {
    let gateways = environment.networks.iter().flat_map(|network| {
        let gateway = move |cidr| Address::from(&network.id).child(Segment::Subnet(cidr)).child(Segment::Gateway);
        network.subnets.iter().filter_map(move |subnet| Some((gateway(subnet.cidr), &subnet.nat.as_ref()?.origin)))
    });
    let machines = environment.machines.iter().map(|machine| (Address::from(&machine.id), &machine.origin));
    machines.chain(environment.assets().map(|asset| (asset.address(), asset.origin()))).chain(gateways)
}

// --- [LOGINS]

fn needs_login(standing: &Environment, placed: &Intent) -> bool {
    let assets = standing.assets().filter(|asset| !matches!(asset.origin(), Origin::Existing(_))).filter_map(|asset| site(asset, standing));
    let mut capacities = ordered(standing).map(|machine| &machine.capacity).chain(assets.map(|(capacity, _)| capacity));
    let mut hosted = placed.resources.instances.iter().filter_map(|instance| instance.placed.provider());
    capacities.any(|capacity| Secret::of_capacity(capacity, None).is_some()) || hosted.any(|service| service.terms().size.is_some())
}

fn billing_scopes(named: &Environment) -> impl Iterator<Item = (BillingScope<'_>, [&Name; 1])> {
    let machines = named.machines.iter().map(|machine| (&machine.id, &machine.capacity));
    let machines = machines.chain(named.retire_machines.iter().map(|retired| (&retired.machine, &retired.capacity)));
    machines.filter_map(move |(machine, capacity)| Some((BillingScope::of(capacity, named)?, [machine.name()])))
}
