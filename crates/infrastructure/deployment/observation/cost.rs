use core::fmt;
use core::num::NonZero;
use core::ops::Range;
use std::collections::BTreeSet;
use std::io;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::HostedService;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::{Name, VariableName};
use zirbana::network::Provider;
use zirbana::provider::ProviderScope;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_compute::offers::Offering;
use zirbana_costs::Gap;
use zirbana_costs::charges::Statement;
use zirbana_costs::prices::Estimate;
use zirbana_costs::rates::Rate;
use zirbana_managed_databases::offers::Offer;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;

use crate::accounts::BillingScope;
use crate::accounts::compute::terms;
use crate::definition::target::placement;
use crate::errors::Outcome;
use crate::errors::failure::Evidence;
use crate::host::{boxed, each};
use crate::operator::Operator;
use crate::services::hosted::origin;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, Failure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Report {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub backend: Name,
    pub environment: Name,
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

// --- [QUOTES]

#[serde_as]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Quote {
    pub resources: BTreeSet<Address>,
    pub product: String,
    pub account: Option<VariableName>,
    #[serde_as(as = "Outcome")]
    #[schemars(with = "Evidence<Listing>")]
    pub evidence: Result<Listing, Failure>,
}

#[derive(Debug, Serialize, Deserialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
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

    fn is_read(&self) -> bool { if let Self::Machine(offering) = self { offering.is_read() } else { self.estimate().is_read() } }
}

impl Quote {
    fn estimate(&self) -> Option<&Estimate> { self.evidence.as_ref().ok().map(Listing::estimate) }

    fn is_read(&self) -> bool { self.evidence.as_ref().is_ok_and(Listing::is_read) }
}

impl fmt::Display for Quote {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · {}", self.resources.iter().format(", "), self.product)?;
        self.account.iter().try_for_each(|account| write!(out, " ({account})"))?;
        match &self.evidence {
            Ok(listing) => write!(out, " · {listing}"),
            Err(failure) => write!(out, " · quote failed · {failure}"),
        }
    }
}

// --- [BILLING]

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Billing {
    #[schemars(with = "Range<String>")]
    pub dates: Range<Date>,
    pub accounts: Vec<Account>,
    pub unread: BTreeSet<Address>,
}

#[serde_as]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Account {
    pub scope: BillingScope,
    pub resources: BTreeSet<Address>,
    #[serde_as(as = "Outcome")]
    #[schemars(with = "Evidence<Statement>")]
    pub evidence: Result<Statement, Failure>,
}

impl Billing {
    fn is_read(&self) -> bool { self.accounts.iter().all(|account| account.evidence.as_ref().is_ok_and(|statement| !statement.gaps.iter().any(Gap::is_unread))) }
}

impl fmt::Display for Billing {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Bills of the accounts of this environment, from {} until {} exclusive", self.dates.start, self.dates.end)?;
        self.accounts.iter().try_for_each(|account| {
            write!(out, "  {} · {} ", account.resources.iter().format(", "), account.scope.account)?;
            match &account.evidence {
                Ok(statement) => write!(out, "{statement}"),
                Err(failure) => writeln!(out, "billing failed · {failure}"),
            }
        })?;
        self.unread.iter().try_for_each(|resource| writeln!(out, "  {resource} · no bill to read"))
    }
}

// --- [RESOURCES]

#[derive(Clone, Copy)]
enum Order<'held> {
    Machine(&'held Machine),
    Asset(Asset<'held>),
    Database(&'held HostedService, Option<NonZero<u16>>),
    Filesystem,
    MountTarget,
}

impl fmt::Display for Order<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Machine(machine) => write!(out, "{}", machine.capacity),
            Self::Asset(Asset::Disk(disk)) => write!(out, "{}", chain!(disk.size.map(|size| size.to_string()), disk.kind.as_ref().map(|kind| kind.name.to_string())).format(" ")),
            Self::Asset(Asset::Address(address)) => write!(out, "{} address", address.family),
            Self::Asset(asset @ (Asset::Snapshot(_) | Asset::Image(_))) => write!(out, "{}", asset.address().kind()),
            Self::Database(service, _) => write!(out, "{service}"),
            Self::Filesystem => out.write_str("shared filesystem"),
            Self::MountTarget => out.write_str("mount target"),
        }
    }
}

struct Resource<'held> {
    address: Address,
    origin: Option<&'held Origin>,
    scope: Option<ProviderScope<'held>>,
    order: Option<Order<'held>>,
}

impl<'held> Resource<'held> {
    fn list(environment: &'held Environment, placed: &'held Intent, state: &'held Snapshot) -> Vec<Self> {
        let machines = environment.machines.iter().map(|machine| (&machine.id, &machine.capacity, Some(&machine.origin), Some(Order::Machine(machine))));
        let machines = machines.chain(environment.retire_machines.iter().map(|retired| (&retired.machine, &retired.capacity, None, None)));
        let machines = machines.map(|(id, capacity, origin, order)| Self { address: id.into(), origin, scope: capacity.provider_scope(), order });
        let assets = environment.assets().map(|asset| {
            let scope = environment.asset_site(asset).map(|site| site.scope);
            Self { address: asset.address(), origin: Some(asset.origin()), scope, order: Some(Order::Asset(asset)) }
        });
        let gateways = environment.networks.iter().flat_map(|network| {
            let scope = network.provider.as_ref().map(Provider::provider_scope);
            network.subnets.iter().filter_map(move |subnet| {
                let address = Address::from(&network.id).child(Segment::Subnet(subnet.cidr)).child(Segment::Gateway);
                Some(Self { address, origin: Some(&subnet.nat.as_ref()?.origin), scope, order: None })
            })
        });
        let filesystems = environment.shared_filesystems.iter().flat_map(|filesystem| {
            filesystem.source.provider_scope().into_iter().flat_map(move |scope| {
                let address = Address::from(&filesystem.id);
                let targets = state.mount_targets(&address).map(|target| (target.clone(), const { &Origin::Create }, Order::MountTarget)).collect::<Vec<_>>();
                let parts = chain!([(address, filesystem.source.origin(), Order::Filesystem)], targets);
                parts.map(move |(address, origin, order)| Self { address, origin: Some(origin), scope: Some(scope), order: Some(order) })
            })
        });
        let databases = placed.resources.instances.iter().filter_map(|instance| {
            let service = instance.hosting.provider()?;
            let order = Some(Order::Database(service, instance.hosting.major()));
            Some(Self { address: instance.address(), origin: Some(origin(environment, instance)), scope: Some(service.provider_scope()), order })
        });
        chain!(machines, assets, filesystems, databases, gateways).collect()
    }

    const fn is_managed(&self) -> bool { matches!(self.origin, Some(Origin::Create | Origin::Adopt { .. })) }

    fn is_due(&self, state: &Snapshot) -> bool { !matches!(self.order, Some(Order::Machine(machine)) if !machine.is_permanent() && matches!(state.availability(machine), Availability::Absent)) }
}

struct Quoted {
    quote: Quote,
    due: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn costs(&self, billed: Option<Range<Date>>) -> Result<(Report, Option<DeploymentError>), DeploymentError> {
        let is_ordered = billed.as_ref().is_none_or(|dates| !dates.is_empty());
        is_ordered.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date"))?;
        let state = self.state().await?;
        let (declared, at) = (state.declaration(self.environment), Timestamp::now());
        let placed = placement(self.document, self.environment, &state.native())?;
        let (operator, resources) = (self.with_environment(&declared), Resource::list(&declared, &placed, &state));
        let billing = OptionFuture::from(billed.map(|dates| boxed(|| operator.bill(dates, &resources, at))));
        let (quoted, billing) = tokio::join!(operator.quote(&resources, &state, at), billing);

        let is_unrated = |quote: &Quote| quote.estimate().is_none_or(|estimate| estimate.rate().is_err());
        let total = Rate::by_currency(quoted.iter().filter(|quoted| !quoted.due.is_empty()).filter_map(|Quoted { quote, due }| Some(quote.estimate()?.fixed()?.times(due.len().into()))));
        let unrated = quoted.iter().filter(|quoted| is_unrated(&quoted.quote)).flat_map(|quoted| &quoted.due).cloned().collect();

        let managed = || resources.iter().filter(|resource| resource.is_managed()).map(|resource| &resource.address);
        let known = quoted.iter().flat_map(|quoted| &quoted.quote.resources).collect::<BTreeSet<_>>();
        let owned = state.resources().filter(|address| state.object(address).is_some_and(|object| object.owner.is_some()));
        let unpriced = managed().chain(owned).filter(|address| !StepKind::of(address).is_some_and(StepKind::is_free) && !known.contains(address)).cloned().collect();
        let unrecorded = managed().filter(|address| !state.resources().any(|recorded| address.contains(recorded))).cloned().collect();
        let existing = resources.iter().filter(|resource| matches!(resource.origin, Some(Origin::Existing(_)))).map(|resource| resource.address.clone()).collect();
        let quotes = quoted.into_iter().map(|quoted| quoted.quote).collect();
        let report = Report { at, backend: self.document.backend.clone(), environment: self.name().clone(), quotes, total, unrated, unpriced, unrecorded, existing, billing };
        let is_read = report.quotes.iter().all(Quote::is_read) && report.billing.iter().all(Billing::is_read);
        Ok((report, (!is_read).then_some(DeploymentError::Unresolved("cost observations"))))
    }

    // --- [QUOTES]

    async fn quote(&self, resources: &[Resource<'_>], state: &Snapshot, at: Timestamp) -> Vec<Quoted> {
        let orders = resources.iter().filter(|resource| resource.is_managed()).filter_map(|resource| {
            let order = resource.order?;
            let terms = if let Order::Machine(machine) = order { Either::Left(terms(machine, self.environment)) } else { Either::Right(&resource.address) };
            Some((terms, [(order, resource)]))
        });
        let quotes = each(grouped::<_, _, Vec<_>>(orders).into_values(), self.run.parallel, async |alike| {
            let (order, Resource { address, scope, .. }) = *alike.first()?;
            let evidence = boxed(|| self.listing(order, address, state, at)).await.map_err(Failure::from).transpose()?;
            let quote = Quote {
                resources: alike.iter().map(|(_, resource)| resource.address.clone()).collect(),
                product: order.to_string(),
                account: scope.and_then(|scope| scope.credential).cloned(),
                evidence,
            };
            Some(Quoted { quote, due: alike.iter().filter(|(_, resource)| resource.is_due(state)).map(|(_, resource)| resource.address.clone()).collect() })
        });
        quotes.await.into_iter().flatten().collect()
    }

    async fn listing(&self, order: Order<'_>, address: &Address, state: &Snapshot, at: Timestamp) -> Result<Option<Listing>, DeploymentError> {
        Ok(match order {
            Order::Machine(machine) => self.accounts.offering(machine, self.environment, at).await?.map(Listing::from),
            Order::Asset(asset) => self.accounts.asset_price(asset, self.environment, at).await?.map(Listing::from),
            Order::Database(service, major) => self.accounts.database_offer(service, major, at).await?.map(Listing::from),
            Order::Filesystem | Order::MountTarget => Some(self.estimate_filesystem(address, state, at).await?.into()),
        })
    }

    // --- [BILLS]

    async fn bill(&self, dates: Range<Date>, resources: &[Resource<'_>], at: Timestamp) -> Billing {
        let (billed, unread): (Vec<_>, _) = resources.iter().partition_map(|Resource { address, scope, order, .. }| {
            let is_billed = !matches!(order, Some(Order::Database(HostedService::DigitaloceanSpaces(_), _)));
            match scope.filter(|_| is_billed).and_then(|scope| BillingScope::of(scope, &self.environment.billing_exports)) {
                Some(scope) => Either::Left((scope, [address.clone()])),
                None => Either::Right(address.clone()),
            }
        });
        let accounts = each(grouped::<_, _, BTreeSet<_>>(billed), self.run.parallel, async |(scope, resources)| {
            let evidence = self.accounts.statement(&scope, dates.clone(), at).await.map_err(|error| DeploymentError::from(error).into());
            Account { scope, resources, evidence }
        });
        let accounts = accounts.await;
        Billing { dates, accounts, unread }
    }
}
