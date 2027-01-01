use core::fmt;
use core::ops::Range;
use std::collections::BTreeSet;
use std::io;

use futures::FutureExt;
use futures::future::{LocalBoxFuture, OptionFuture};
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::hosting::HostedService;
use zirbana::machine::assets::Asset;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::{Name, VariableName};
use zirbana::network::Provider;
use zirbana::provider::ProviderScope;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_costs::prices::Price;
use zirbana_costs::{Gap, Partial, charges::Statement, rates::Cost};
use zirbana_managed_databases::offers::Offer;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;

use crate::accounts::BillingScope;
use crate::accounts::compute::terms;
use crate::errors::failure::report;
use crate::host::{boxed, each};
use crate::operator::Operator;
use crate::services::hosted::origin;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[report]
pub struct Report {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub backend: Name,
    pub environment: Name,
    pub quotes: Vec<Quote>,
    #[schemars(description = "What the resources cost together however much they are used, in each currency. Members of a machine pool count once they are ordered.")]
    pub total: Vec<Cost>,
    #[schemars(description = "Resources that cost by use, or at a price nobody knows. The total has only what is due for them each hour.")]
    pub unrated: BTreeSet<Address>,
    pub unpriced: BTreeSet<Address>,
    pub unrecorded: BTreeSet<Address>,
    pub existing: BTreeSet<Address>,
    pub billing: Option<Billing>,
}

impl fmt::Display for Report {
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

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[schemars(rename = "Evidence_of_{T}")]
pub enum Evidence<T> {
    Failed { failure: DeploymentError },
    Read(T),
}

impl<T> Evidence<T> {
    pub const fn read(&self) -> Option<&T> { if let Self::Read(value) = self { Some(value) } else { None } }
}

impl<T> From<Result<T, DeploymentError>> for Evidence<T> {
    fn from(read: Result<T, DeploymentError>) -> Self { read.map_or_else(|failure| Self::Failed { failure }, Self::Read) }
}

// --- [CATALOG]

#[report]
pub struct Quote {
    pub resources: BTreeSet<Address>,
    #[schemars(description = "Resources that are charged now. Members of a machine pool are once they are ordered.")]
    pub due: BTreeSet<Address>,
    pub product: String,
    pub account: Option<VariableName>,
    pub evidence: Evidence<Listing>,
}

impl Quote {
    fn estimate(&self) -> Option<&Partial<Price>> { self.evidence.read().map(Listing::estimate) }
    fn is_read(&self) -> bool { self.evidence.read().is_some_and(Listing::is_read) }
}

impl fmt::Display for Quote {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · {}", self.resources.iter().format(", "), self.product)?;
        self.account.iter().try_for_each(|account| write!(out, " ({account})"))?;
        match &self.evidence {
            Evidence::Read(listing) => write!(out, " · {listing}"),
            Evidence::Failed { failure } => write!(out, " · quote failed · {failure}"),
        }
    }
}

#[report(Clone, derive_more::Display, derive_more::From, strum::EnumTryAs)]
pub enum Listing {
    Machine(zirbana_compute::offers::Offer),
    Asset(Partial<Price>),
    Database(Offer),
}

impl Listing {
    pub(crate) const fn estimate(&self) -> &Partial<Price> {
        match self {
            Self::Machine(offer) => &offer.estimate,
            Self::Asset(estimate) => estimate,
            Self::Database(offer) => &offer.estimate,
        }
    }

    pub(crate) fn obstacle(&self) -> Option<(FailureClass, String)> {
        match self {
            Self::Machine(offer) => offer.is_unavailable().then(|| (FailureClass::Unavailable, "the provider reports no available location".to_owned())),
            Self::Asset(_) => None,
            Self::Database(offer) => (!offer.restrictions.is_empty()).then(|| (FailureClass::Refused, offer.restrictions.iter().join(", "))),
        }
    }

    fn is_read(&self) -> bool { if let Self::Machine(offer) = self { offer.is_read() } else { self.estimate().is_read() } }
}

// --- [STATEMENTS]

#[report]
pub struct Billing {
    #[schemars(with = "Range<String>")]
    pub dates: Range<Date>,
    pub accounts: Vec<Account>,
    pub unread: BTreeSet<Address>,
}

impl Billing {
    fn is_read(&self) -> bool { self.accounts.iter().all(|account| account.evidence.read().is_some_and(|statement| !statement.gaps.iter().any(Gap::is_unread))) }
}

impl fmt::Display for Billing {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Bills of the accounts of this environment, from {} until {} exclusive", self.dates.start, self.dates.end)?;
        self.accounts.iter().try_for_each(|account| {
            write!(out, "  {} · {} ", account.resources.iter().format(", "), account.scope.account)?;
            match &account.evidence {
                Evidence::Read(statement) => write!(out, "{statement}"),
                Evidence::Failed { failure } => writeln!(out, "billing failed · {failure}"),
            }
        })?;
        self.unread.iter().try_for_each(|resource| writeln!(out, "  {resource} · no bill to read"))
    }
}

#[report]
pub struct Account {
    pub scope: BillingScope,
    pub resources: BTreeSet<Address>,
    pub evidence: Evidence<Statement>,
}

// --- [ORDERS]

struct Resource<'held> {
    address: Address,
    origin: Option<&'held Origin>,
    scope: Option<ProviderScope<'held>>,
}

impl Resource<'_> {
    const fn is_managed(&self) -> bool { matches!(self.origin, Some(Origin::Create | Origin::Adopt { .. })) }
}

struct Order<'held> {
    product: String,
    machine: Option<&'held Machine>,
    listing: LocalBoxFuture<'held, Result<Option<Listing>, DeploymentError>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn costs(&self, billed: Option<Range<Date>>) -> Result<(Report, Option<DeploymentError>), DeploymentError> {
        let is_ordered = billed.as_ref().is_none_or(|dates| !dates.is_empty());
        is_ordered.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date"))?;
        let state = self.state().await?;
        let (declared, at) = (state.declaration(self.environment), Timestamp::now());
        let placed = state.intent(self)?;
        let operator = self.with_environment(&declared);
        let (resources, orders): (Vec<_>, Vec<_>) = operator.resources(&placed, &state, at).unzip();
        let billing = OptionFuture::from(billed.map(|dates| boxed(|| operator.bill(dates, &resources, at))));
        let (quotes, billing) = tokio::join!(operator.quote(resources.iter().zip(orders), &state), billing);

        let is_unrated = |quote: &&Quote| quote.estimate().is_none_or(|estimate| estimate.cost().is_err());
        let due = quotes.iter().filter(|quote| !quote.due.is_empty());
        let due = due.filter_map(|quote| Some(quote.estimate()?.fixed().ok()?.into_iter().map(move |cost| cost.times(quote.due.len().into()))));
        let total = Cost::totals(due.flatten());
        let unrated = quotes.iter().filter(is_unrated).flat_map(|quote| &quote.due).cloned().collect();

        let managed = || resources.iter().filter(|resource| resource.is_managed()).map(|resource| &resource.address);
        let known = quotes.iter().flat_map(|quote| &quote.resources).collect::<BTreeSet<_>>();
        let owned = state.resources().filter(|address| state.object(address).is_some_and(|object| object.owner.is_some()));
        let unpriced = managed().chain(owned).filter(|address| !StepKind::of(address).is_some_and(StepKind::is_free) && !known.contains(address)).cloned().collect();
        let unrecorded = managed().filter(|address| !state.resources().any(|recorded| address.contains(recorded))).cloned().collect();
        let existing = resources.iter().filter(|resource| matches!(resource.origin, Some(Origin::Existing(_)))).map(|resource| resource.address.clone()).collect();
        let report = Report { at, backend: self.document.backend.clone(), environment: self.name().clone(), quotes, total, unrated, unpriced, unrecorded, existing, billing };
        let is_read = report.quotes.iter().all(Quote::is_read) && report.billing.iter().all(Billing::is_read);
        Ok((report, (!is_read).then_some(DeploymentError::unresolved("cost observations"))))
    }

    fn resources<'held>(&'held self, placed: &'held Intent, state: &'held Snapshot, at: Timestamp) -> impl Iterator<Item = (Resource<'held>, Option<Order<'held>>)> {
        let (named, accounts) = (self.environment, &self.accounts);
        let machines = named.machines.iter().map(move |machine| {
            let listing = async move { Ok(accounts.machine_offer(machine, named, at).await?.map(Listing::from)) };
            let order = Order { product: machine.capacity.to_string(), machine: Some(machine), listing: listing.boxed_local() };
            (Resource { address: (&machine.id).into(), origin: Some(&machine.origin), scope: machine.capacity.provider_scope() }, Some(order))
        });
        let retired = named.retire_machines.iter().map(move |retired| {
            let address = Address::from(&retired.machine);
            let scope = state.recorded_capacity(&address).and_then(Capacity::provider_scope);
            (Resource { address, origin: None, scope }, None)
        });
        let assets = named.assets().map(move |asset| {
            let product = match asset {
                Asset::Disk(disk) => chain!(disk.size.map(|size| size.to_string()), disk.kind.as_ref().map(|kind| kind.name.to_string())).join(" "),
                Asset::Address(address) => format!("{} address", address.family),
                Asset::Snapshot(_) | Asset::Image(_) => asset.address().kind().to_string(),
            };
            let listing = async move { Ok(accounts.asset_price(asset, named, at).await?.map(Listing::from)) };
            let scope = named.asset_site(asset).map(|site| site.scope);
            (Resource { address: asset.address(), origin: Some(asset.origin()), scope }, Some(Order { product, machine: None, listing: listing.boxed_local() }))
        });
        let gateways = named.networks.iter().flat_map(|network| {
            let scope = network.provider.as_ref().map(Provider::provider_scope);
            network.subnets.iter().filter_map(move |subnet| {
                let address = Address::from(&network.id).child(Segment::Subnet(subnet.cidr)).child(Segment::Gateway);
                Some((Resource { address, origin: Some(&subnet.nat.as_ref()?.origin), scope }, None))
            })
        });
        let filesystems = named.shared_filesystems.iter().filter_map(|filesystem| Some((filesystem, filesystem.source.provider_scope()?))).flat_map(move |(filesystem, scope)| {
            let address = Address::from(&filesystem.id);
            let targets = state.mount_targets(&address).map(|target| (target.clone(), const { &Origin::Create }, "mount target")).collect::<Vec<_>>();
            chain!([(address, filesystem.source.origin(), "shared filesystem")], targets).map(move |(address, origin, product)| {
                let priced = address.clone();
                let listing = async move { Ok(Some(self.estimate_filesystem(&priced, state, at).await?.into())) };
                (Resource { address, origin: Some(origin), scope: Some(scope) }, Some(Order { product: product.to_owned(), machine: None, listing: listing.boxed_local() }))
            })
        });
        let databases = placed.resources.instances.iter().filter_map(move |instance| {
            let service = instance.hosting.provider()?;
            let listing = async move { Ok(accounts.database_offer(service, instance.hosting.major(), at).await?.map(Listing::from)) };
            let scope = (!matches!(service, HostedService::DigitaloceanSpaces(_))).then(|| service.provider_scope());
            let order = Order { product: service.to_string(), machine: None, listing: listing.boxed_local() };
            Some((Resource { address: instance.address(), origin: Some(origin(named, instance)), scope }, Some(order)))
        });
        chain!(machines, retired, assets, filesystems, databases, gateways)
    }

    async fn quote<'held>(&self, orders: impl Iterator<Item = (&'held Resource<'held>, Option<Order<'held>>)>, state: &Snapshot) -> Vec<Quote> {
        let orders = orders.filter(|(resource, _)| resource.is_managed()).filter_map(|(resource, order)| {
            let order = order?;
            Some((order.machine.map(|machine| terms(machine, self.environment)).ok_or(&resource.address), [(resource, order)]))
        });
        let quotes = each(grouped::<_, _, Vec<_>>(orders).into_values(), self.run.parallel, async |alike| {
            let is_due = |order: &Order<'_>| order.machine.is_none_or(|machine| machine.is_permanent() || state.target(machine).availability != Availability::Absent);
            let due = alike.iter().filter(|(_, order)| is_due(order)).map(|(resource, _)| resource.address.clone()).collect();
            let resources = alike.iter().map(|(resource, _)| resource.address.clone()).collect();
            let (Resource { scope, .. }, Order { product, listing, .. }) = alike.into_iter().next()?;
            Some(Quote { resources, due, product, account: scope.and_then(|scope| scope.credential).cloned(), evidence: listing.await.transpose()?.into() })
        });
        quotes.await.into_iter().flatten().collect()
    }

    async fn bill(&self, dates: Range<Date>, resources: &[Resource<'_>], at: Timestamp) -> Billing {
        let (billed, unread): (Vec<_>, _) =
            resources.iter().partition_map(|Resource { address, scope, .. }| match scope.and_then(|scope| BillingScope::of(scope, &self.environment.billing_exports)) {
                Some(scope) => Either::Left((scope, [address.clone()])),
                None => Either::Right(address.clone()),
            });
        let accounts = each(grouped::<_, _, BTreeSet<_>>(billed), self.run.parallel, async |(scope, resources)| {
            let evidence = self.accounts.statement(&scope, dates.clone(), at).await.into();
            Account { scope, resources, evidence }
        });
        let accounts = accounts.await;
        Billing { dates, accounts, unread }
    }
}
