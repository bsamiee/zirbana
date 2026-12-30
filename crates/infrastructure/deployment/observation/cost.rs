use core::num::NonZero;
use core::ops::Range;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::filesystem::{Server, SharedFilesystem};
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::{Name, VariableName};
use zirbana::network::Vpc;
use zirbana::project::Document;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_compute::offers::Offering;
use zirbana_costs::charges::Statement;
use zirbana_costs::prices::Estimate;
use zirbana_costs::rates::{Rate, Unrated};
use zirbana_managed_databases::offers::Offer;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, ServicePlacement};

use crate::DeploymentError;
use crate::accounts::compute::{site, terms};
use crate::accounts::credentials::Secret;
use crate::accounts::providers::Place;
use crate::accounts::{AccountError, Accounts, BillingScope};
use crate::changes::is_free;
use crate::definition::target;
use crate::errors::Outcome;
use crate::host::{Host, Run};
use crate::machines::filesystems::hosted;
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::availability::Availability;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Report<'document> {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub backend: &'document Name,
    pub environment: &'document Name,
    pub quotes: Vec<Quote>,
    #[schemars(description = "What the resources cost together however much they are used, one rate for each currency. Members of a machine pool count once they are ordered.")]
    pub total: Vec<Rate>,
    #[schemars(description = "Resources that cost by use, or at a rate nobody knows. The total has only what is due for them each hour.")]
    pub unrated: BTreeSet<Address>,
    pub unpriced: BTreeSet<Address>,
    pub unrecorded: BTreeSet<Address>,
    pub existing: BTreeSet<Address>,
    pub billing: Option<Billing>,
}

impl Report<'_> {
    #[must_use]
    pub fn is_partial(&self) -> bool { !self.quotes.iter().all(Quote::is_read) || !self.billing.iter().all(Billing::is_read) }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}/{} · catalog prices of the declared sizes at {}", self.backend, self.environment, self.at)?;
        self.quotes.iter().try_for_each(|quote| writeln!(out, "  {quote}"))?;
        Some(&self.total).filter(|total| !total.is_empty()).into_iter().try_for_each(|total| writeln!(out, "  in total · {}", total.iter().format(" and ")))?;
        [
            (&self.unrated, "cost by use or at a rate nobody knows, which the total leaves out"),
            (&self.unpriced, "price unknown"),
            (&self.unrecorded, "not created yet"),
            (&self.existing, "existing, managed elsewhere"),
        ]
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
    pub evidence: Result<Listing, DeploymentError>,
}

#[derive(Debug, Serialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Listing {
    Machine(Offering),
    Asset(Estimate),
    Database(Offer),
}

impl Listing {
    fn rate(&self) -> Result<Rate, Unrated> {
        match self {
            Self::Machine(offering) => offering.rate(),
            Self::Asset(estimate) => estimate.rate(),
            Self::Database(offer) => offer.estimate.rate(),
        }
    }

    fn fixed(&self) -> Option<Rate> {
        let fixed = |estimate: &Estimate| estimate.is_complete().then(|| estimate.fixed().ok()).flatten().flatten();
        match self {
            Self::Machine(offering) => offering.rate().ok(),
            Self::Asset(estimate) => fixed(estimate),
            Self::Database(offer) => fixed(&offer.estimate),
        }
    }

    fn is_read(&self) -> bool {
        let is_read = |estimate: &Estimate| estimate.failures.is_empty();
        match self {
            Self::Machine(offering) => offering.unread.is_empty() && offering.estimates().all(is_read),
            Self::Asset(estimate) => is_read(estimate),
            Self::Database(offer) => is_read(&offer.estimate),
        }
    }
}

impl Quote {
    fn new<L>(resources: BTreeSet<Address>, product: impl fmt::Display, account: Option<&VariableName>, answer: Result<Option<L>, impl Into<DeploymentError>>) -> Option<Self>
    where Listing: From<L> {
        answer.transpose().map(|answer| Self { resources, product: product.to_string(), account: account.cloned(), evidence: answer.map(Listing::from).map_err(Into::into) })
    }

    fn fixed(&self) -> Option<Rate> { self.evidence.as_ref().ok()?.fixed() }

    fn is_rated(&self) -> bool { self.evidence.as_ref().is_ok_and(|listing| listing.rate().is_ok()) }

    fn is_read(&self) -> bool { self.evidence.as_ref().is_ok_and(Listing::is_read) }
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
pub struct Billing {
    #[schemars(with = "Range<String>")]
    pub dates: Range<Date>,
    pub accounts: Vec<Account>,
    pub unread: BTreeSet<Address>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Account {
    pub scope: BillingScope,
    pub resources: BTreeSet<Address>,
    #[serde_as(serialize_as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<Statement>")]
    pub evidence: Result<Statement, AccountError>,
}

impl Billing {
    fn is_read(&self) -> bool { self.accounts.iter().all(|account| account.evidence.as_ref().is_ok_and(|statement| statement.failures.is_empty())) }
}

impl fmt::Display for Billing {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Bills of the accounts of this environment, from {} until {} exclusive", self.dates.start, self.dates.end)?;
        self.accounts.iter().try_for_each(|account| {
            write!(out, "  {} · ", account.resources.iter().format(", "))?;
            match &account.evidence {
                Ok(statement) => write!(out, "{statement}"),
                Err(error) => writeln!(out, "billing failed · {}", std::error::Report::new(error)),
            }
        })?;
        self.unread.iter().try_for_each(|resource| writeln!(out, "  {resource} · no bill to read"))
    }
}

struct Billed {
    dates: Range<Date>,
    accounts: BTreeMap<BillingScope, BTreeSet<Address>>,
    unread: BTreeSet<Address>,
}

impl Billed {
    fn new(dates: Range<Date>, standing: &Environment, placed: &Intent) -> Self {
        let machines = standing.machines.iter().map(|machine| (Address::from(&machine.id), &machine.capacity));
        let machines = machines.chain(standing.retire_machines.iter().map(|retired| (Address::from(&retired.machine), &retired.capacity)));
        let machines = machines.map(|(address, capacity)| (address, Place::of_capacity(capacity, None), capacity.credential_scope()));
        let assets = standing.assets().filter_map(|asset| site(asset, standing).map(|(capacity, credential)| (asset.address(), Place::of_capacity(capacity, None), credential)));
        let networks = standing.networks.iter().filter_map(|network| Some((network, network.provider.as_ref()?)));
        let gateways = networks.flat_map(|(network, provider)| gateways(network).map(move |(address, _)| (address, Some(Place::from(provider)), provider.credential_scope())));
        let services = placed.resources.instances.iter().filter_map(|instance| Some((instance.address(), instance.hosting.provider()?)));
        let services = services.map(|(address, service)| (address, Some(Place::from(service)), service.terms().credential));
        let filesystems = supplied_filesystems(standing).map(|(filesystem, credential)| (Address::from(&filesystem.id), Place::of_filesystem(&filesystem.source), credential));
        let (billed, unread): (Vec<_>, _) = chain!(machines, assets, filesystems, gateways, services).partition_map(|(address, place, credential)| {
            match place.and_then(|place| BillingScope::of(place, credential, &standing.billing_exports)) {
                Some(scope) => Either::Left((scope, [address])),
                None => Either::Right(address),
            }
        });
        Self { dates, accounts: grouped(billed), unread }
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
        let orders = grouped::<_, _, Vec<_>>(ordered(self.standing).map(|machine| (terms(machine, self.standing), [machine])));
        let quotes = each(orders.into_values(), self.parallel, async |machines| {
            let machine = machines.first()?;
            let resources = machines.iter().map(|machine| Address::from(&machine.id)).collect();
            Quote::new(resources, &machine.capacity, machine.capacity.credential_scope(), self.accounts.offering(machine, self.standing, self.at).await)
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
        let hosted = placed.resources.instances.iter().filter_map(|instance| Some((instance, instance.hosting.provider()?)));
        let quotes = each(hosted, self.parallel, async |(instance, service)| {
            let offer = self.accounts.database_offer(service, instance.hosting.major(), self.at).await;
            Quote::new(BTreeSet::from([instance.address()]), service, service.terms().credential, offer)
        });
        quotes.await
    }

    async fn filesystems(self, state: &Snapshot) -> Vec<Option<Quote>> {
        let ordered = supplied_filesystems(self.standing).filter(|(filesystem, _)| !matches!(filesystem.origin(), Origin::Existing(_)));
        let parts = ordered.flat_map(|(filesystem, credential)| {
            let address = Address::from(&filesystem.id);
            let targets = hosted::recorded_targets(&address, state).cloned().collect::<Vec<_>>();
            iter::once(address).chain(targets).map(move |part| (part, credential))
        });
        let quotes = each(parts, self.parallel, async |(address, credential)| {
            let product = if address.segments().len() == 1 { "shared filesystem" } else { "mount target" };
            let estimate = hosted::estimate(&address, self.standing, self.accounts, state, self.at).await;
            Quote::new(BTreeSet::from([address]), product, credential, estimate.map(Some))
        });
        quotes.await
    }

    async fn billing(self, Billed { dates, accounts, unread }: Billed) -> Billing {
        let statements = each(accounts, self.parallel, async |(scope, resources)| {
            let evidence = self.accounts.statement(&scope, dates.clone(), self.at).await;
            Account { scope, resources, evidence }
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
    let billed = billed.map(|dates| Billed::new(dates, &standing, &placed));
    let is_billed = billed.as_ref().is_some_and(|billed| !billed.accounts.is_empty());
    let logins = OptionFuture::from((is_billed || needs_login(&standing, &placed)).then(|| run.bounded(async || operator.supplier_accounts().await)));
    let pricing = Pricing { accounts: logins.await.transpose()?.unwrap_or(&operator.accounts), standing: &standing, at, parallel: run.parallel };
    let billing = OptionFuture::from(billed.map(|billed| pricing.billing(billed)));
    let (machines, assets, filesystems, databases, billing) =
        tokio::join!(Box::pin(pricing.machines()), Box::pin(pricing.assets()), Box::pin(pricing.filesystems(&state)), Box::pin(pricing.databases(&placed)), Box::pin(billing));
    let quotes = chain!(machines, assets, filesystems, databases).flatten().collect::<Vec<_>>();

    let is_unordered = |machine: &&Machine| !machine.is_permanent() && matches!(state.availability(machine), Availability::Absent);
    let unordered = standing.machines.iter().filter(is_unordered).map(|machine| Address::from(&machine.id)).collect::<BTreeSet<_>>();
    let counted = quotes.iter().map(|quote| (quote, &quote.resources - &unordered)).filter(|(_, resources)| !resources.is_empty()).collect::<Vec<_>>();
    let rates = counted.iter().filter_map(|(quote, resources)| Some(quote.fixed()?.times(resources.len() as u64)));
    let unrated = counted.iter().filter(|(quote, _)| !quote.is_rated()).flat_map(|(_, resources)| resources.iter().cloned());

    let (existing, managed): (BTreeSet<_>, Vec<_>) = supplied(&standing).partition_map(|(address, origin)| match origin {
        Origin::Existing(_) => Either::Left(address),
        Origin::Create | Origin::Adopt(_) => Either::Right(address),
    });
    let hosted = placed.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some()).map(Instance::address);
    let stated = managed.into_iter().chain(hosted).collect::<BTreeSet<_>>();
    let owned = state.resources().filter(|address| state.object(address).is_some_and(|held| held.owner.is_some()));
    let quoted = quotes.iter().flat_map(|quote| &quote.resources).collect::<BTreeSet<_>>();
    let is_unpriced = |address: &&Address| !is_free(address) && !quoted.contains(*address);
    let unpriced = stated.iter().chain(owned).filter(is_unpriced).cloned().collect();
    let unrecorded = stated.iter().filter(|address| !state.resources().any(|held| address.contains(held))).cloned().collect();
    let (total, unrated) = (Rate::by_currency(rates), unrated.collect());
    Ok(Report { at, backend: &document.backend, environment: named.id.name(), quotes, total, unrated, unpriced, unrecorded, existing, billing })
}

// --- [RESOURCES]

fn ordered(environment: &Environment) -> impl Iterator<Item = &Machine> { environment.machines.iter().filter(|machine| !matches!(machine.origin, Origin::Existing(_))) }

fn gateways(network: &Vpc) -> impl Iterator<Item = (Address, &Origin)> {
    network.subnets.iter().filter_map(|subnet| Some((Address::from(&network.id).child(Segment::Subnet(subnet.cidr)).child(Segment::Gateway), &subnet.nat.as_ref()?.origin)))
}

fn supplied(environment: &Environment) -> impl Iterator<Item = (Address, &Origin)> {
    let gateways = environment.networks.iter().flat_map(gateways);
    let machines = environment.machines.iter().map(|machine| (Address::from(&machine.id), &machine.origin));
    let filesystems = supplied_filesystems(environment).map(|(filesystem, _)| (Address::from(&filesystem.id), filesystem.origin()));
    machines.chain(environment.assets().map(|asset| (asset.address(), asset.origin()))).chain(filesystems).chain(gateways)
}

fn supplied_filesystems(environment: &Environment) -> impl Iterator<Item = (&SharedFilesystem, Option<&VariableName>)> {
    environment
        .shared_filesystems
        .iter()
        .filter_map(|filesystem| if let Server::Supplier(scope) = environment.filesystem_server(&filesystem.id)? { Some((filesystem, scope.credential)) } else { None })
}

// --- [LOGINS]

fn needs_login(standing: &Environment, placed: &Intent) -> bool {
    let assets = standing.assets().filter(|asset| !matches!(asset.origin(), Origin::Existing(_))).filter_map(|asset| site(asset, standing));
    let mut capacities = ordered(standing).map(|machine| &machine.capacity).chain(assets.map(|(capacity, _)| capacity));
    let mut hosted = placed.resources.instances.iter().filter_map(|instance| instance.hosting.provider());
    let mut filesystems = supplied_filesystems(standing).filter(|(filesystem, _)| !matches!(filesystem.origin(), Origin::Existing(_)));
    capacities.any(|capacity| Secret::of_capacity(capacity, None).is_some()) || filesystems.next().is_some() || hosted.any(|service| service.terms().size.is_some())
}
