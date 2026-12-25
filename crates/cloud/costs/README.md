# [CLOUD_COSTS]

`zirbana-costs` reads what a cloud or hosting account was charged, day by day, and what the public catalogs ask for a product. Charges of all providers have the same fields, which serialize under the column names of the [FOCUS](https://focus.finops.org) billing specification.

Sign in with [`zirbana-accounts`](../accounts/README.md). This package never changes an account, but AWS and Google Cloud bill what it reads. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[ADD_UP_A_MONTH]

```toml
[dependencies]
jiff = "1"
rust_decimal = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-costs = { version = "0.0.0", features = ["digitalocean"] }
```

This function adds up the charges of November by currency, and fails when one could not be read.

```rust
use std::collections::BTreeMap;
use std::error::Error;

use jiff::Timestamp;
use jiff::civil::date;
use rust_decimal::Decimal;
use zirbana_accounts::digitalocean::Client;
use zirbana_costs::charges::Billing;

pub async fn november(token: &str) -> Result<BTreeMap<String, Decimal>, Box<dyn Error>> {
    let period = date(2026, 11, 1)..date(2026, 12, 1);
    let statement = Client::connect(token)?.statement(period, Timestamp::now()).await?;
    if let Some(warning) = statement.warnings.first() {
        return Err(warning.as_str().into());
    }
    let mut totals = BTreeMap::<String, Decimal>::new();
    for charge in statement.charges {
        *totals.entry(charge.billing_currency).or_default() += charge.billed_cost;
    }
    Ok(totals)
}
```

Periods end on the first day that is not in them. `Ok` does not mean complete: what could not be read is named in `warnings`. Look there before you add anything up.

## [02]-[CHARGES]

Each provider is a feature, and no feature is on by default. `statement` covers the whole account, subscription or project, whoever ordered what is in it.

| [INDEX] | [FEATURE]      | [ACCOUNT]                 | [DETAIL]                                                 |
| :-----: | :------------- | :------------------------ | :------------------------------------------------------- |
|  [01]   | `aws`          | `aws::Account`            | Resource for the last 14 days, region and service before |
|  [02]   | `azure`        | `azure::Subscription`     | Resource, region, service and meter, before tax          |
|  [03]   | `digitalocean` | `digitalocean::Client`    | Product and region, as estimates                         |
|  [04]   | `google`       | `charges::google::Export` | What your BigQuery export holds, less discounts          |
|  [05]   | `hostinger`    | `hostinger::Client`       | Subscriptions with renewal price and date, and a warning |

Credentials need these rights to read charges:
- AWS: `ce:GetCostAndUsage`, `ce:GetCostAndUsageWithResources`
- Azure: `Cost Management Reader` on the subscription
- DigitalOcean: scopes `billing:read` and `account:read`
- Google Cloud: `resourcemanager.projects.get`, `bigquery.jobs.create`, `bigquery.tables.getData`
- Hostinger: any API token, which can also buy

Hostinger reports what each subscription costs and not what it charged, so `charges` stays empty there and `warnings` says so.

Taxes, purchases, credits and adjustments are charges too, told apart by `Charge::category`. Credits are negative.

- AWS bills $0.01 for each page of Cost Explorer. A statement reads up to four lists, with one page or more each
- AWS names resources only if you turn that on in the preferences of Cost Management. The amounts are complete without it, but a warning remains
- Azure shows charges under an Enterprise or Customer Agreement only once the agreement lets account owners view them
- Google Cloud has charges only in a billing export to BigQuery. Name its table in `Export::table`. Only the detailed export names resources
- BigQuery bills each scan. Name the export table itself, as a view is scanned whole

Reading charges is tested with answers written from the API references. Compare the first statement of an account with its invoice.

## [03]-[PRICES]

| [INDEX] | [FEATURE]      | [FUNCTION]                   | [READS]                                               | [RIGHTS]                  |
| :-----: | :------------- | :--------------------------- | :---------------------------------------------------- | :------------------------ |
|  [01]   | `aws-prices`   | `prices::aws::on_demand`     | On-demand products of a service that match your terms | `pricing:GetProducts`     |
|  [02]   | `azure`        | `prices::azure::on_demand`   | Meters of a service that match your terms             | No account                |
|  [03]   | `digitalocean` | `prices::digitalocean::skus` | Products of the groups you name                       | Any token                 |
|  [04]   | `google`       | `prices::google::skus`       | Every SKU of a service. `covers` selects a region     | Cloud Billing API enabled |

AWS, Azure and DigitalOcean return a `Listing`. `Listing::quote` returns the prices of the products you select, with a warning for each rate it could not read. `Listing::prices` returns all of them or fails. For Google Cloud, `prices::google::price` reads one SKU.

Prices are public rates without the discounts of your account. A rate that depends on the amount used, or has a unit other than an item, a GiB or a GB for a time, gives no `Price`. Its error states the rate as published, for an estimate of your own. `Price::of_bytes` turns a rate per GiB or GB into the price of a size. `Charge::Cap` is not a further cost, but the most a month of the same product can cost.
