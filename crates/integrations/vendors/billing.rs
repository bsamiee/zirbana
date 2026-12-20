use core::num::NonZero;
use core::ops::Range;

use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, GroupDefinition, GroupDefinitionType};
use aws_types::SdkConfig;
use futures::{StreamExt, stream};
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_document::machine::Capacity;
use zirbana_document::names::VariableName;

use crate::account::{Accounts, Provider};
use crate::compute::hostinger::Subscription;
use crate::digitalocean::Api;
use crate::error::{VendorsError, aws_error, sdk};
use crate::http::collect_pages;

// --- [MODELS] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "provider", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Scope<'account> {
    Aws { credential: Option<&'account VariableName> },
    Azure { credential: Option<&'account VariableName>, subscription: &'account str },
    Digitalocean { credential: Option<&'account VariableName> },
    Google { credential: Option<&'account VariableName>, project: &'account str },
    Hostinger { credential: Option<&'account VariableName> },
}

impl<'account> Scope<'account> {
    #[must_use]
    pub fn of(capacity: &'account Capacity) -> Option<Self> {
        let credential = capacity.credential_scope();
        match capacity {
            Capacity::Aws(_) => Some(Self::Aws { credential }),
            Capacity::Azure(spec) => Some(Self::Azure { credential, subscription: &spec.subscription }),
            Capacity::Digitalocean(_) => Some(Self::Digitalocean { credential }),
            Capacity::Hostinger(_) => Some(Self::Hostinger { credential }),
            Capacity::Google(spec) => Some(Self::Google { credential, project: &spec.project }),
            Capacity::Ssh(_) | Capacity::Incus(_) => None,
        }
    }

    pub async fn read(self, accounts: &Accounts, dates: Range<Date>) -> Result<Bill, VendorsError> {
        let provider = match self {
            Self::Aws { .. } => Provider::Aws,
            Self::Azure { .. } => Provider::Azure,
            Self::Digitalocean { .. } => Provider::Digitalocean,
            Self::Hostinger { .. } => Provider::Hostinger,
            Self::Google { .. } => Provider::Google,
        };
        (!dates.is_empty()).then_some(()).ok_or_else(|| sdk(provider, "select a billing date range")(format!("{} must precede {}", dates.start, dates.end)))?;
        match self {
            Self::Aws { credential } => aws(&accounts.scope(credential).aws("us-east-1", provider).await?, dates).await,
            Self::Azure { credential, subscription } => azure::observe(accounts.scope(credential).azure(provider).await?, subscription, dates).await,
            Self::Digitalocean { credential } => digitalocean(&accounts.scope(credential).digitalocean(provider)?, dates).await,
            Self::Google { credential, project } => google::observe(accounts.scope(credential).google(provider).await?.as_ref(), project, dates).await,
            Self::Hostinger { credential } => {
                let subscriptions = accounts.scope(credential).hostinger(provider)?.subscriptions().await?;
                Ok(Bill::Hostinger { credential: credential.cloned(), subscriptions })
            }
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
        balance: Option<Balance>,
        #[serde(flatten)]
        usage: Usage,
    },
    Google {
        project: String,
        account: Option<String>,
        enabled: bool,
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
            Self::Aws { usage, .. } | Self::Azure { usage, .. } | Self::Digitalocean { usage, .. } | Self::Google { usage, .. } => &usage.charges,
            Self::Hostinger { .. } => &[],
        }
    }
}

// --- [OPERATIONS] -----------------------------------------------------------------------

async fn aws(config: &SdkConfig, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let provider = Provider::Aws;
    let caller = aws_sdk_sts::Client::new(config).get_caller_identity().send().await.map_err(aws_error("identify the AWS billing account"))?;
    let account = caller.account.filter(|id| !id.is_empty()).ok_or_else(|| sdk(provider, "identify the AWS billing account")("the caller identity omitted the account ID"))?;
    let client = aws_sdk_costexplorer::Client::from_conf(aws_sdk_costexplorer::config::Builder::from(config).region(aws_sdk_costexplorer::config::Region::new("us-east-1")).build());
    let interval = DateInterval::builder().start(dates.start.to_string()).end(dates.end.to_string()).build().map_err(sdk(provider, "form the Cost Explorer date range"))?;
    let filter = Expression::builder().dimensions(DimensionValues::builder().key(Dimension::LinkedAccount).values(&account).build()).build();
    let group = |dimension: Dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build();
    let metric = "UnblendedCost";
    let request =
        client.get_cost_and_usage().time_period(interval).granularity(Granularity::Daily).filter(filter).group_by(group(Dimension::Service)).group_by(group(Dimension::Region)).metrics(metric);
    let pages = collect_pages(provider, None, async |token| {
        let response = request.clone().set_next_page_token(token).send().await.map_err(aws_error("read Cost Explorer daily usage"))?;
        let rows = response.results_by_time().iter().flat_map(|time| {
            time.groups().iter().map(move |dimension| {
                let missing = || format!("AWS returned an incomplete Cost Explorer charge for {:?}", dimension.keys());
                let date = time.time_period().ok_or_else(missing)?.start().parse::<Date>().map_err(|error| error.to_string())?;
                let [service, region] = dimension.keys() else { return Err(missing()) };
                let value = dimension.metrics().and_then(|metrics| metrics.get(metric)).ok_or_else(missing)?;
                let amount = value.amount().ok_or_else(missing)?.parse().map_err(|error: rust_decimal::Error| error.to_string())?;
                Ok(DailyCharge {
                    date,
                    currency: value.unit().filter(|unit| !unit.is_empty()).ok_or_else(missing)?.to_owned(),
                    amount,
                    region: (!region.is_empty()).then(|| region.clone()),
                    meter: None,
                    resource: None,
                    group: (!service.is_empty()).then(|| service.clone()),
                    estimated: time.estimated(),
                })
            })
        });
        let next = response
            .next_page_token()
            .map(|continuation| (!continuation.is_empty()).then(|| Some(continuation.to_owned())).ok_or_else(|| "AWS returned an empty Cost Explorer continuation token".to_owned()))
            .transpose();
        Ok((rows.collect(), next))
    })
    .await;
    Ok(Bill::Aws { account, usage: Usage::new(dates, pages) })
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Balance {
    #[serde(rename = "account_balance")]
    pub account: Option<Decimal>,
    pub generated_at: Option<Timestamp>,
    #[serde(rename = "month_to_date_balance")]
    pub month_to_date: Option<Decimal>,
    pub month_to_date_usage: Option<Decimal>,
}

#[derive(Deserialize)]
struct Insights {
    current_page: NonZero<u64>,
    total_pages: u64,
    data_points: Vec<Insight>,
}

#[derive(Deserialize)]
struct Insight {
    start_date: Option<Date>,
    total_amount: Option<Decimal>,
    currency: Option<String>,
    region: Option<String>,
    sku: Option<String>,
    description: Option<String>,
    group_description: Option<String>,
}

async fn digitalocean(api: &Api, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let (identity, balance, mut usage) = tokio::join!(api.account(), api.get::<Balance>(["customers", "my", "balance"], &[]), insights(api, dates));
    let (team, identity_gap) = match &identity {
        Ok(account) => match account.team() {
            Some(team) => (Some(team.to_owned()), None),
            None => (None, Some("DigitalOcean did not report the billing team".to_owned())),
        },
        Err(error) => (None, Some(error.to_string())),
    };
    usage.unresolved.extend(identity_gap.into_iter().chain(balance.as_ref().err().map(ToString::to_string)));
    Ok(Bill::Digitalocean { team, balance: balance.ok(), usage })
}

async fn insights(api: &Api, dates: Range<Date>) -> Usage {
    let windows =
        core::iter::successors(Some(dates.start), |date| date.checked_add(31.days()).ok()).take_while(|start| *start < dates.end).map(|start| start..start.saturating_add(31.days()).min(dates.end));
    let (charges, unresolved) = stream::iter(windows)
        .then(|window| insight_window(api, window))
        .fold((Vec::new(), Vec::new()), |(mut charges, mut unresolved), (rows, gaps)| {
            charges.extend(rows);
            unresolved.extend(gaps);
            core::future::ready((charges, unresolved))
        })
        .await;
    Usage::new(dates, (charges, unresolved))
}

async fn insight_window(api: &Api, dates: Range<Date>) -> (Vec<DailyCharge>, Vec<String>) {
    let provider = Provider::Digitalocean;
    let start = dates.start.to_string();
    let end = dates.end.yesterday().unwrap_or(dates.start).to_string();
    collect_pages(provider, 1_u64, async |page| {
        let cursor = page.to_string();
        let query = [("page", cursor.as_str()), ("per_page", "200")];
        let response = api.get::<Insights>(["billing", "my", "insights", &start, &end], &query).await?;
        match response.current_page.get() {
            actual if actual != page => Err(sdk(provider, "read the next billing insights page")(format!("page {actual} returned for page {page} over {start}–{end}"))),
            actual if actual > response.total_pages && !(page == 1 && response.total_pages == 0 && response.data_points.is_empty()) =>
                Err(sdk(provider, "read the next billing insights page")(format!("page {actual} exceeds {} reported pages over {start}–{end}", response.total_pages))),
            _ => {
                let observed = response
                    .data_points
                    .into_iter()
                    .map(|item| {
                        let date = item.start_date.ok_or_else(|| "A billing insight omitted the usage date".to_owned())?;
                        let amount = item.total_amount.ok_or_else(|| format!("The {date} billing insight omitted the amount"))?;
                        Ok(DailyCharge {
                            date,
                            currency: item.currency.unwrap_or_else(|| "USD".to_owned()),
                            amount,
                            region: item.region,
                            meter: item.sku,
                            resource: item.description,
                            group: item.group_description,
                            estimated: true,
                        })
                    })
                    .filter(|item| item.as_ref().map_or(true, |charge| dates.contains(&charge.date)));
                Ok((observed.collect(), Ok(page.checked_add(1).filter(|following| *following <= response.total_pages))))
            }
        }
    })
    .await
}

mod azure;

mod google;
pub use google::{CatalogEntry, CatalogQuery, Price, Tier, google_catalog};
