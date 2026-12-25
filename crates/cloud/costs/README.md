# [CLOUD_COSTS]

`zirbana-costs` reads what cloud and hosting accounts were charged and what a provider's catalog asks. Charges of every provider arrive in one record whose fields carry the column names of the [FOCUS](https://focus.finops.org) billing specification.

Each provider is a feature: `aws`, `azure`, `digitalocean`, `google` and `hostinger`. No feature is on by default.

## [01]-[READ_CHARGES]

```toml
[dependencies]
jiff = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-costs = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use jiff::Timestamp;
use jiff::civil::date;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;
use zirbana_costs::charges::{Billing, Statement};

pub async fn november(token: &str) -> Result<Statement, ProviderError> {
    Client::connect(token)?.statement(date(2026, 11, 1)..date(2026, 12, 1), Timestamp::now()).await
}
```

`Statement` holds the charges of the period by day, the account's balances and subscriptions where the provider reports them, and warnings for rows or pages it left incomplete. A `Charge` states its cost, currency and category, and names the service, region, resource and owner where the provider reports them.

| [INDEX] | [ACCOUNT]                 | [CHARGES]                                                                        |
| :-----: | :------------------------ | :------------------------------------------------------------------------------- |
|  [01]   | `aws::Account`            | Cost Explorer, by resource for the last 14 days and by region and service before |
|  [02]   | `azure::Subscription`     | Cost Management, by resource, region, service, meter and charge type             |
|  [03]   | `charges::google::Export` | BigQuery billing export in `table`. Without one, the billing status alone        |
|  [04]   | `digitalocean::Client`    | Billing insights by SKU and region, with the balance                             |
|  [05]   | `hostinger::Client`       | Subscriptions with their renewal price and dates                                 |

AWS bills $0.01 for each page Cost Explorer returns. A statement asks for usage by resource, usage by region, and taxes, fees, credits and refunds by service. When the account has no data by resource, it asks again for the last 14 days by region.

`table` takes the standard or detailed export, or a view of either. Reading it needs `bigquery.tables.getData` on the table and `bigquery.jobs.create` in the project. BigQuery bills the scan. An export table, known by the name Google gives it, is scanned from the day before the period, and a detailed one names the resource of each charge. A view is scanned whole and names no resources.

## [02]-[READ_PRICES]

`prices::Price` is one rate: its amount and currency, what it measures and the period it covers. A `Listing` holds the products a catalog returned and the failure that ended the read early. A `Product` holds its attributes and `rates`. A rate that is no single price is an error naming it: usage tiers, conditions and units without a `Measure` or `Period`.

- `Listing::quote` returns the prices of the products a caller selects, with a warning for each unread rate or for a selection without any
- `Listing::prices` returns every price. A read that ended early or an unread rate is its error, and a catalog without a match is an empty list

Amounts keep the currency of the catalog: AWS charges CNY in China and EUR in its European Sovereign Cloud. AWS sizes disks in GiB and prices them per GB, which reads as `Gibibyte`. Azure meters per GB stay unread.

- `prices::aws::on_demand` reads the on-demand products of an AWS service. It refuses GovCloud and omits Capacity Blocks
- `prices::azure::hourly` reads the meters an Azure service charges by the hour, per item or GiB, at the rate in effect at `at`
- `prices::digitalocean::skus` reads the billing SKUs of DigitalOcean product groups, child groups included. A monthly cap is a price of its own
- `prices::google::skus` returns the SKUs of a Google Cloud service with every tier, as `google-cloud-billing-v1` models them

Each Google client keeps the SKUs it read for its lifetime. `covers` selects those of a region, and `price` reads the single public rate of one.
