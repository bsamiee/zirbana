use core::num::NonZero;
use core::ops::Range;

use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, GroupDefinition, GroupDefinitionType};
use aws_types::SdkConfig;
use chrono::NaiveDate;
use futures::future;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
use zirbana_document::machine::Capacity;
use zirbana_document::names::VariableName;

use crate::compute::hostinger::{Subscription, VpsClient};
use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, sdk};
use crate::http::collect_pages;

// --- [MODELS] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "provider", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Scope<'account> {
    Aws { credential: Option<&'account VariableName>, region: &'account str },
    Azure { credential: Option<&'account VariableName>, subscription: &'account str },
    Digitalocean { credential: Option<&'account VariableName> },
    Hostinger { credential: Option<&'account VariableName> },
}

impl<'account> Scope<'account> {
    #[must_use]
    pub fn of(capacity: &'account Capacity) -> Option<Self> {
        let credential = capacity.credential_scope();
        match capacity {
            Capacity::Aws(spec) => Some(Self::Aws { credential, region: &spec.region }),
            Capacity::Azure(spec) => Some(Self::Azure { credential, subscription: &spec.subscription }),
            Capacity::Digitalocean(_) => Some(Self::Digitalocean { credential }),
            Capacity::Hostinger(_) => Some(Self::Hostinger { credential }),
            Capacity::Ssh(_) | Capacity::Google(_) | Capacity::Incus(_) => None,
        }
    }

    pub async fn read(self, accounts: &Accounts<'_>, dates: Range<Date>) -> Result<Bill, VendorsError> {
        match self {
            Self::Aws { credential, region } => Account::Aws { config: &accounts.scope(credential).aws(region, Provider::Aws).await?, region }.read(dates).await,
            Self::Azure { credential, subscription } => Account::Azure { manager: accounts.scope(credential).azure(Provider::Azure).await?, subscription }.read(dates).await,
            Self::Digitalocean { credential } => Account::Digitalocean(&accounts.scope(credential).digitalocean(Provider::Digitalocean)?).read(dates).await,
            Self::Hostinger { credential } => Account::Hostinger { client: &accounts.scope(credential).hostinger(Provider::Hostinger)?, credential }.read(dates).await,
        }
    }
}

#[derive(Debug)]
pub enum Account<'client> {
    Aws { config: &'client SdkConfig, region: &'client str },
    Azure { manager: &'client crate::azure::ResourceManager, subscription: &'client str },
    Digitalocean(&'client rsdo::Client),
    Hostinger { client: &'client VpsClient, credential: Option<&'client VariableName> },
}

impl Account<'_> {
    pub async fn read(self, dates: Range<Date>) -> Result<Bill, VendorsError> {
        let provider = match self {
            Self::Aws { .. } => Provider::Aws,
            Self::Azure { .. } => Provider::Azure,
            Self::Digitalocean(_) => Provider::Digitalocean,
            Self::Hostinger { .. } => Provider::Hostinger,
        };
        (!dates.is_empty()).then_some(()).ok_or_else(|| sdk(provider, "select a billing date range")(format!("{} must precede {}", dates.start, dates.end)))?;
        match self {
            Self::Aws { config, region } => aws(config, region, dates).await,
            Self::Azure { manager, subscription } => azure::observe(manager, subscription, dates).await,
            Self::Digitalocean(client) => digitalocean(client, dates).await,
            Self::Hostinger { client, credential } => client.subscriptions().await.map(|subscriptions| Bill::Hostinger { credential: credential.cloned(), subscriptions }),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyCharge {
    pub date: Date,
    pub currency: String,
    pub amount: Decimal,
    pub region: Option<String>,
    pub meter: Option<String>,
    pub resource: Option<String>,
    pub group: Option<String>,
    pub estimated: bool,
}

#[derive(Debug, Serialize)]
pub struct Usage {
    pub dates: Range<Date>,
    pub charges: Vec<DailyCharge>,
    pub unresolved: Vec<String>,
}

impl Usage {
    fn new(dates: Range<Date>, (charges, unresolved): (Vec<DailyCharge>, Vec<String>)) -> Self {
        let charges = charges.into_iter().filter(|charge| dates.contains(&charge.date)).collect();
        Self { dates, charges, unresolved }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "provider", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Bill {
    Aws {
        account: String,
        #[serde(flatten)]
        usage: Usage,
    },
    Azure {
        subscription: String,
        #[serde(flatten)]
        usage: Usage,
    },
    Digitalocean {
        team: Option<String>,
        balance: Option<rsdo::types::BalanceGetResponse>,
        #[serde(flatten)]
        usage: Usage,
    },
    Hostinger {
        credential: Option<VariableName>,
        subscriptions: Vec<Subscription>,
    },
}

impl Bill {
    #[must_use]
    pub fn charges(&self) -> &[DailyCharge] {
        match self {
            Self::Aws { usage, .. } | Self::Azure { usage, .. } | Self::Digitalocean { usage, .. } => &usage.charges,
            Self::Hostinger { .. } => &[],
        }
    }
}

// --- [OPERATIONS] -----------------------------------------------------------------------

async fn aws(config: &SdkConfig, region: &str, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let provider = Provider::Aws;
    let caller = aws_sdk_sts::Client::new(config).get_caller_identity().send().await.map_err(sdk(provider, "identify the AWS billing account"))?;
    let account = caller.account.filter(|id| !id.is_empty()).ok_or_else(|| sdk(provider, "identify the AWS billing account")("the caller identity omitted the account ID"))?;
    let client = aws_sdk_costexplorer::Client::from_conf(aws_sdk_costexplorer::config::Builder::from(config).region(aws_sdk_costexplorer::config::Region::new("us-east-1")).build());
    let interval = DateInterval::builder().start(dates.start.to_string()).end(dates.end.to_string()).build().map_err(sdk(provider, "form the Cost Explorer date range"))?;
    let filter = Expression::builder()
        .and(Expression::builder().dimensions(DimensionValues::builder().key(Dimension::LinkedAccount).values(&account).build()).build())
        .and(Expression::builder().dimensions(DimensionValues::builder().key(Dimension::Region).values(region).build()).build())
        .build();
    let group = |dimension: Dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build();
    let metric = "UnblendedCost";
    let request =
        client.get_cost_and_usage().time_period(interval).granularity(Granularity::Daily).filter(filter).group_by(group(Dimension::Service)).group_by(group(Dimension::UsageType)).metrics(metric);
    let pages = collect_pages(provider, None, async |token| {
        let response = request.clone().set_next_page_token(token).send().await.map_err(sdk(provider, "read Cost Explorer daily usage"))?;
        let rows = response.results_by_time().iter().flat_map(|time| {
            time.groups().iter().map(move |group| {
                let missing = || format!("AWS returned an incomplete Cost Explorer charge for {:?}", group.keys());
                let date = time.time_period().ok_or_else(missing)?.start().parse::<Date>().map_err(|error| error.to_string())?;
                let [service, usage] = group.keys() else { return Err(missing()) };
                let value = group.metrics().and_then(|metrics| metrics.get(metric)).ok_or_else(missing)?;
                let amount = value.amount().ok_or_else(missing)?.parse().map_err(|error: rust_decimal::Error| error.to_string())?;
                Ok(DailyCharge {
                    date,
                    currency: value.unit().filter(|unit| !unit.is_empty()).ok_or_else(missing)?.to_owned(),
                    amount,
                    region: Some(region.to_owned()),
                    meter: Some(usage.clone()),
                    resource: None,
                    group: Some(service.clone()),
                    estimated: time.estimated(),
                })
            })
        });
        let next =
            response.next_page_token().map(|token| (!token.is_empty()).then(|| Some(token.to_owned())).ok_or_else(|| "AWS returned an empty Cost Explorer continuation token".to_owned())).transpose();
        Ok((rows.collect(), next))
    })
    .await;
    Ok(Bill::Aws { account, usage: Usage::new(dates, pages) })
}

async fn digitalocean(http: &rsdo::Client, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let provider = Provider::Digitalocean;
    let (identity, balance) = future::join(http.account_get(), http.balance_get()).await;
    let identity = identity.map(|answer| answer.into_inner().account.as_ref().and_then(crate::digitalocean::team_id).map(str::to_owned)).map_err(sdk(provider, "read the billing team ID"));
    let balance = balance.map(|answer| answer.into_inner()).map_err(sdk(provider, "read the current account balance"));
    let unresolved = [identity.as_ref().err(), balance.as_ref().err()].into_iter().flatten().map(ToString::to_string).collect::<Vec<_>>();
    let team = identity.unwrap_or_default();
    let mut usage = match &team {
        Some(team) => insights(http, team, dates).await,
        None => Usage { dates, charges: Vec::new(), unresolved: vec!["DigitalOcean did not identify the team to query for billing insights".to_owned()] },
    };
    usage.unresolved.extend(unresolved);
    Ok(Bill::Digitalocean { team, balance: balance.ok(), usage })
}

async fn insights(http: &rsdo::Client, team: &str, dates: Range<Date>) -> Usage {
    let urn = format!("do:team:{team}");
    let span = dates.start.until(dates.end).ok().map(|span| span.get_days());
    let requested = [dates.start, dates.end].map(|date| date.to_string().parse::<NaiveDate>());
    let (span, start, end) = match (span, requested) {
        (Some(span @ 1..=31), [Ok(start), Ok(end)]) => (span, start, end),
        _ => return Usage { dates, charges: Vec::new(), unresolved: vec!["DigitalOcean billing insights require a date range of 1 to 31 days".to_owned()] },
    };
    let provider = Provider::Digitalocean;
    let pages = collect_pages(provider, NonZero::<u64>::MIN, async |page| {
        let response = http.billing_insights_list(&urn, &start, &end, Some(page), None).await.map_err(sdk(provider, "read daily billing insights"))?.into_inner();
        match (u64::try_from(response.current_page), u64::try_from(response.total_pages)) {
            (Ok(actual), Ok(total)) if actual == page.get() && (actual <= total || (total == 0 && response.data_points.is_empty())) => {
                let observed = response.data_points.into_iter().map(|item| {
                    let date = item.start_date.ok_or_else(|| "A billing insight omitted the usage date".to_owned())?.to_string().parse::<Date>().map_err(|error| error.to_string())?;
                    let amount = item.total_amount.ok_or_else(|| format!("The {date} billing insight omitted the amount"))?.parse().map_err(|error: rust_decimal::Error| error.to_string())?;
                    Ok(DailyCharge { date, currency: "USD".to_owned(), amount, region: item.region, meter: item.sku, resource: item.description, group: item.group_description, estimated: true })
                });
                Ok((observed.collect(), Ok(page.checked_add(1).filter(|following| following.get() <= total))))
            }
            _ => Err(sdk(provider, "read the next billing insights page")(format!("page {} returned for page {page} over {span} days", response.current_page))),
        }
    })
    .await;
    Usage::new(dates, pages)
}

mod azure;
