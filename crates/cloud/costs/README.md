# [CLOUD_COSTS]

`zirbana-costs` reads daily account charges and public catalog rates. Charge fields serialize under [FOCUS](https://focus.finops.org) column names.

Sign in with [`zirbana-accounts`](../accounts/README.md). Reads leave account resources unchanged. AWS and Google Cloud bill some reads. Use the nightly Rust selected by [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[MONTHLY_TOTALS]

```toml
[dependencies]
jiff = "1"
rust_decimal = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-costs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Sum November charges by currency. Return a warning as an error when the provider returns an incomplete statement.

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

Periods start inclusively and end exclusively. Check `Statement::warnings` before computing totals.

## [02]-[CHARGES]

Provider features are disabled by default. `Billing::statement` covers the whole account, subscription or project regardless of resource ownership.

| [INDEX] | [FEATURE]      | [ACCOUNT]                 | [DETAIL]                                                 |
| :-----: | :------------- | :------------------------ | :------------------------------------------------------- |
|  [01]   | `aws`          | `aws::Account`            | Resource for the last 14 days, region and service before |
|  [02]   | `azure`        | `azure::Subscription`     | Resource and charge type, before tax                     |
|  [03]   | `digitalocean` | `digitalocean::Client`    | Product and region, as estimates                         |
|  [04]   | `google`       | `charges::google::Export` | What your BigQuery export holds, less discounts          |
|  [05]   | `hostinger`    | `hostinger::Client`       | Subscriptions with renewal price and date, and a warning |

Credentials need these rights to read charges:
- AWS: `ce:GetCostAndUsage`, `ce:GetCostAndUsageWithResources`
- Azure: `Cost Management Reader` on the subscription
- DigitalOcean: scopes `billing:read` and `account:read`
- Google Cloud: `resourcemanager.projects.get`, `bigquery.jobs.create`, `bigquery.tables.getData`
- Hostinger: any API token, which can also buy

Hostinger returns subscription prices and warns that billed charges are unavailable. `Charge::category` distinguishes usage, purchases, taxes, credits and adjustments. Credits are negative.

- AWS bills $0.01 for each page of Cost Explorer. A statement reads up to four lists, with one page or more each
- AWS names resources only if you turn that on in the preferences of Cost Management. The amounts are complete without it, but a warning remains
- Azure shows charges under an Enterprise or Customer Agreement only once the agreement lets account owners view them
- DigitalOcean warns and returns available estimates for periods starting before Billing Insights began on December 1, 2025
- Google Cloud has charges only in a billing export to BigQuery. Name its table in `Export::table`. Only the detailed export names resources
- Google Cloud uses the export's billing account. When accounts differ, the statement omits its account ID and lists them in a warning
- BigQuery bills each scan. Name the export table itself, as a view is scanned whole

Compare an account's first statement with its invoice. [DigitalOcean Billing Insights](https://docs.digitalocean.com/platform/billing/insights/)

## [03]-[PRICES]

| [INDEX] | [FEATURE]      | [FUNCTION]                   | [READS]                                               | [RIGHTS]                  |
| :-----: | :------------- | :--------------------------- | :---------------------------------------------------- | :------------------------ |
|  [01]   | `aws-prices`   | `prices::aws::on_demand`     | On-demand products of a service that match your terms | `pricing:GetProducts`     |
|  [02]   | `azure`        | `prices::azure::on_demand`   | Meters of a service that match your terms             | No account                |
|  [03]   | `digitalocean` | `prices::digitalocean::skus` | Products of the groups you name                       | Any token                 |
|  [04]   | `google`       | `prices::google::skus`       | Every SKU of a service. `covers` selects a region     | Cloud Billing API enabled |

AWS, Azure and DigitalOcean return a `Listing`. `Listing::quote` returns the prices of the products you select, with a warning for each rate it could not read. `Listing::prices` returns all of them or fails. For Google Cloud, `prices::google::price` reads one SKU.

Prices exclude account discounts. Rates with unsupported units or quantity tiers return an error with the published rate. `Price::of_bytes` converts a rate per GiB or GB to the price of a size. `prices::Charge::Cap` gives the maximum monthly charge for that product.
