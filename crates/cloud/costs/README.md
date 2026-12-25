# [CLOUD_COSTS]

`zirbana-costs` reads what a cloud or hosting account was charged, day by day, and what the public catalogs ask for a product. Charges of all providers have the same fields, which serialize under the column names of the [FOCUS](https://focus.finops.org) billing specification.

Sign in with [`zirbana-accounts`](../accounts/README.md). The package reads only and never changes an account. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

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

Periods end on the first day that is not in them. `Ok` does not mean complete. Pages and rows that could not be read are text in `warnings`, beside the charges that were. Look there before you add anything up.

## [02]-[CHARGES]

Each provider is a feature, and no feature is on by default. `statement` covers the whole account, subscription or project, whoever ordered what is in it.

| [INDEX] | [FEATURE]      | [ACCOUNT]                 | [DETAIL]                                                        |
| :-----: | :------------- | :------------------------ | :-------------------------------------------------------------- |
|  [01]   | `aws`          | `aws::Account`            | Resource for the last 14 days, region and service before        |
|  [02]   | `azure`        | `azure::Subscription`     | Resource, resource group, region, service and meter, before tax |
|  [03]   | `digitalocean` | `digitalocean::Client`    | Product and region, with the balance. All charges are estimates |
|  [04]   | `google`       | `charges::google::Export` | What your BigQuery export holds, less discounts                 |
|  [05]   | `hostinger`    | `hostinger::Client`       | No charges. Subscriptions with their renewal price and date     |

`Charge::category` separates usage from purchases, taxes, credits and adjustments. Credits are negative. On Google Cloud, `owner` holds the label `owning-request` of the resource.

AWS:
- Cost Explorer bills $0.01 for each page. Each statement reads up to four lists, with one page or more
- Charges by resource must be turned on in the preferences of Cost Management
- Where they are off, the last 14 days are read by region. The amounts are then complete, and a warning still names the refusal

Google Cloud:
- `Export::table` names the standard or detailed billing export, or a view of one. Only the detailed one names resources
- Without a table, the statement says whether billing is enabled, and a warning says that charges are missing
- BigQuery bills the scan. Export tables are scanned from the day before the period. Views are scanned whole

Hostinger lists what each subscription costs and never what it charged. Its statement always has a warning that says so.

## [03]-[PRICES]

| [INDEX] | [FEATURE]      | [FUNCTION]                   | [READS]                                                                     |
| :-----: | :------------- | :--------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | `aws-prices`   | `prices::aws::on_demand`     | On-demand products of a service that match your terms, such as `regionCode` |
|  [02]   | `azure`        | `prices::azure::hourly`      | Meters a service charges by the hour, at the rate valid at a time           |
|  [03]   | `digitalocean` | `prices::digitalocean::skus` | Products of the groups you name                                             |
|  [04]   | `google`       | `prices::google::skus`       | Every SKU of a service. `covers` selects those of a region                  |

AWS, Azure and DigitalOcean return a `Listing`. `Listing::quote` returns the prices of the products you select, with a warning for each rate it could not read. `Listing::prices` returns all of them or fails. For Google Cloud, `prices::google::price` reads one SKU.

Each `Price` is one public rate, without the discounts of your account. Rates that depend on the amount used or have an unknown unit are errors that name them.

- `Price::unit_rate` converts a rate per hour, day or week to one per second, so that providers can be compared
- `Charge::Cap` is the most a month can cost. DigitalOcean states it as a second price of the same product
- `Measure::Gibibyte` is also what AWS calls GB for disks. Azure meters per GB and month are errors
- Currencies are those of the catalog. AWS states CNY in China and EUR in its European Sovereign Cloud
- AWS has no price list in GovCloud, and the call is refused there
- Google clients keep the SKUs they read. Open a new client to see new prices

## [04]-[RIGHTS]

| [INDEX] | [PROVIDER]   | [CHARGES]                                                                         | [PRICES]                  |
| :-----: | :----------- | :-------------------------------------------------------------------------------- | :------------------------ |
|  [01]   | AWS          | `ce:GetCostAndUsage`, `ce:GetCostAndUsageWithResources`                           | `pricing:GetProducts`     |
|  [02]   | Azure        | `Cost Management Reader` on the subscription                                      | No account                |
|  [03]   | DigitalOcean | Scopes `billing:read` and `account:read`                                          | Any token                 |
|  [04]   | Google Cloud | `resourcemanager.projects.get`, `bigquery.jobs.create`, `bigquery.tables.getData` | Cloud Billing API enabled |
|  [05]   | Hostinger    | Any API token, which can also buy                                                 |                           |

Under an Enterprise or Customer Agreement, Azure shows charges only once the agreement lets account owners view them.

Reading prices is tested with rows from the live price lists of AWS, Azure and DigitalOcean. Charges, and the prices of Google Cloud, are tested with answers written from the API references. Compare the first statement of an account with its invoice.
