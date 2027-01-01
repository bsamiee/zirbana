# [CLOUD_COSTS]

`zirbana-costs` says what something costs per hour, reads the public price lists of cloud companies and the daily charges of an account. Charge fields serialize under [FOCUS](https://focus.finops.org) column names.

Sign in with [`zirbana-accounts`](../accounts/README.md). Reads leave account resources unchanged. AWS and Google Cloud bill some reads. Use the nightly Rust selected by [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[MONTHLY_TOTALS]

```toml
[dependencies]
futures = "0.3"
itertools = "0.16"
jiff = "1"
rust_decimal = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-costs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Sum November charges by currency. The first charge that is missing ends the sum with the reason, as a total would hide it.

```rust
use std::collections::HashMap;

use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::date;
use rust_decimal::Decimal;
use zirbana_accounts::{ProviderError, digitalocean::Team};
use zirbana_costs::charges::Billing;
use zirbana_costs::rates::Currency;

pub async fn november(token: &str) -> Result<HashMap<Currency, Decimal>, ProviderError> {
    let period = date(2026, 11, 1)..date(2026, 12, 1);
    let team = Team::connect(token, None)?;
    let charges = team.charges(period, Timestamp::now()).try_collect::<Vec<_>>().await?;
    Ok(charges.into_iter().map(|charge| (charge.billing_currency, charge.billed_cost)).into_grouping_map().sum())
}
```

Periods start inclusively and end exclusively. For a report, take `Billing::statement`. It returns what could be read, in the order of the days, with balances and subscriptions. `Statement::gaps` says what is missing:
- `Gap::Unread` is a read that failed. Asking again may help
- `Gap::Omitted` is missing without such a failure, such as charges that a supplier never reports

## [02]-[CHARGES]

Provider features are disabled by default. `Billing::statement` covers the whole account, subscription or project regardless of resource ownership.

| [INDEX] | [FEATURE]      | [ACCOUNT]                 | [DETAIL]                                                 |
| :-----: | :------------- | :------------------------ | :------------------------------------------------------- |
|  [01]   | `aws`          | `aws::Account`            | Resource for the last 14 days, region and service before |
|  [02]   | `azure`        | `azure::Subscription`     | Resource and charge type, before tax                     |
|  [03]   | `digitalocean` | `digitalocean::Team`      | Product and region, as estimates                         |
|  [04]   | `google`       | `charges::google::Export` | What your BigQuery export holds, less discounts          |
|  [05]   | `hostinger`    | `hostinger::Client`       | Subscriptions with renewal price and date, no charges    |

Credentials need these rights to read charges:
- AWS: `ce:GetCostAndUsage`, `ce:GetCostAndUsageWithResources`
- Azure: `Cost Management Reader` on the subscription
- DigitalOcean: scopes `billing:read` and `account:read`
- Google Cloud: `resourcemanager.projects.get`, `bigquery.jobs.create`, `bigquery.tables.getData`
- Hostinger: any API token, which can also buy

Hostinger returns subscription prices and names its charges as a gap. `Charge::category` distinguishes usage, purchases, taxes, credits and adjustments. Credits are negative.

- AWS bills $0.01 for each page of Cost Explorer. A statement reads up to four lists, with one page or more each
- AWS names resources only if you turn that on in the preferences of Cost Management
- Without that setting, or when the read of resources fails, charges at AWS name their region instead
- No amount is missing then, and a gap says why. In the stream of `charges`, it is an error of the kind `Unsupported`
- Azure and AWS state the type of a charge that is no usage in `Charge::description`, such as `Refund`
- Azure shows charges under an Enterprise or Customer Agreement only once the agreement lets account owners view them
- DigitalOcean has estimates since Billing Insights began on December 1, 2025. Earlier days are a gap
- Google Cloud has charges only in a billing export to BigQuery, whose table `Export::table` names. Without one, all charges are a gap
- Google Cloud’s FOCUS export has other columns and is refused. Name the standard or the detailed one
- Only the detailed export of Google Cloud names resources
- Google Cloud charges the billing account itself for support and commitments, which belong to no project. Each is a gap
- `Statement::billing_account_ids` names who pays, which is the subscription at Azure
- `Charge::billing_account_id` names it for one charge, as a Google Cloud project can move from one billing account to another
- Google Cloud projects without an open billing account are a gap
- Days are those of UTC. Invoices of Google Cloud count theirs in US Pacific time
- BigQuery bills each scan. Name the export table itself, as a view is scanned whole

Compare an account's first statement with its invoice. [DigitalOcean Billing Insights](https://docs.digitalocean.com/platform/billing/insights/)

## [03]-[RATES]

`Rate` is an amount over a period, as somebody declares a limit or a list states a price. `Cost` is what something costs, by the hour and by the month. `rates` and `prices` need no feature, so programs without an account can use them.

```rust
use rust_decimal::Decimal;
use zirbana_costs::Partial;
use zirbana_costs::prices::{CostError, Price};
use zirbana_costs::rates::{Currency, Period, Rate};

pub fn affordable(server: &Partial<Price>) -> Result<Option<u64>, CostError> {
    let limit = Rate { amount: Decimal::from(300), currency: Currency::USD, per: Period::Month };
    Ok(server.cost()?.count_within(limit))
}
```

- `Cost::from` takes a `Rate` over any `Period`. A month has 730 hours, and a year twelve months
- `Cost::capped` states the most that a whole month costs. Hours, days and weeks keep their full price
- `over` gives the amount for a period. A month and a year follow the cap
- `times` is what so many cost, also a fraction of one
- `count_within` is how many fit into a limit, and `None` when the limit is in another currency
- 96 a month pays for a server at 0.14286 an hour with a cap of 96, and 200 a month for four servers at 50
- `Cost::totals` adds up costs and returns one for each currency. What is free takes part in none, unless everything is
- JSON of a `Rate` is `{ "amount": 300, "currency": "USD", "per": "month" }`
- JSON of a `Cost` is `{ "currency": "USD", "hourly": 0.14286, "monthly": 96 }`
- Costs have 15 significant digits, so one read back from JSON equals the one that was written

## [04]-[PRICES]

`Price` is what one product costs an order. Its `Charge` says how it is paid:

| [INDEX] | [CHARGE]  | [EXAMPLE]                                      | [COST]                               |
| :-----: | :-------- | :--------------------------------------------- | :----------------------------------- |
|  [01]   | `Usage`   | Server, disk of 100 GiB                        | `Cost` of the ordered quantity       |
|  [02]   | `Metered` | GiB sent to another zone, snapshot of any size | `None`, as it follows from use       |
|  [03]   | `Prepaid` | Plan at Hostinger for a month or a year        | Renewal amount, spread over its term |

`PriceList::price` says what a quantity of the one product costs that a query selects, and `PriceList::products` lists all it selects, on demand. `Query::service` and `Query::terms` use the names of the supplier's own list, and `Query::region` leaves out what the region does not sell.

| [INDEX] | [FEATURE]      | [LIST]               | [SERVICE]                             | [RIGHTS]                  |
| :-----: | :------------- | :------------------- | :------------------------------------ | :------------------------ |
|  [01]   | `aws-prices`   | `aws::Account`       | Service code, such as `AmazonEC2`     | `pricing:GetProducts`     |
|  [02]   | `azure`        | `azure::Client`      | Service name, such as `Storage`       | No account                |
|  [03]   | `digitalocean` | `digitalocean::Team` | Product group, such as `reserved-ips` | Any token                 |
|  [04]   | `google`       | `google::Client`     | Service ID, such as `6F81-5844-456A`  | Cloud Billing API enabled |

`prices::azure::RetailPrices` reads the public list of Azure without a login. Each client reads a list once per query and day in UTC, so one that runs for weeks follows new prices. The time you pass selects among prices that start later, which Azure alone lists. AWS, DigitalOcean and Google Cloud answer with those of today.

```rust
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_costs::Partial;
use zirbana_costs::prices::{Price, PriceList, Quantity, Query, azure::RetailPrices};

pub async fn addresses(count: u32) -> Result<Partial<Price>, ProviderError> {
    let standard = [("productName", "IP Addresses"), ("skuName", "Standard")];
    let query = Query { service: "Virtual Network", region: Some("westeurope"), terms: &standard };
    RetailPrices::connect()?.price(query, Quantity::Pieces(count.into()), Timestamp::now()).await
}
```

`Product::unit_price` is what the list states for a unit. You say with a `Quantity` how much of it you order:
- `Pieces` counts servers, addresses or provisioned IOPS, and `Quantity::ONE` is one of them
- `Bytes` is a size. `Quantity::capacity` rounds one up to whole GiB, as suppliers allocate disks
- `Metered` is what nobody knows before it is used, such as traffic or the size of a snapshot
- Products with other amounts beyond a quantity stay `Metered` too, as suppliers count that over the whole account

`Partial` holds what could be read, and in `gaps` what is missing. It serves prices, quotas and every other list with parts that can fail:
- `whole` returns the items, or an `Incomplete` with the gaps
- `is_read` is `false` when something could not be read, so asking again may help
- `omit` adds what nobody states. `collect` and `extend` join `Partial` values with their gaps
- Results, options and errors convert into a `Partial`. A `ProviderError` of the kind `Unsupported` is a `Gap::Omitted`, any other a `Gap::Unread`

`Partial<Price>` is the estimate of an order. Collect the parts that are billed beside each other, such as a server and its disk:
- `Partial::of` prices the one product among those you pass, such as a list you filtered yourself. None of them, or more than one, is a gap
- `cost` is what all parts cost together, or a `CostError`, so a limit on cost holds
- `CostError` says why: a part has no price or follows from use, no term was chosen, or the parts are charged in different currencies
- `fixed` is what is due however much is used, one `Cost` for each currency
- `Price::free` is a price of 0 for what a supplier gives away
- Free allowances are no part of a price
- `PriceList::meters` indexes a list by an attribute. `Meters::by` lets you filter products and choose how to compare names
- `Meters::estimate` prices a quantity of one meter. Pass `Quantity::Metered` for future use or `None` when the order omits a required quantity
- `Meters::google` shares a daily list across regions. `total` adds the meters of a machine or keeps each price when a total is unknown
- `google::COMPUTE_ENGINE` is the ID of the service that lists machines and their disks

Prices exclude taxes and account discounts.

## [05]-[QUOTES]

`quotes::Quote` is what a supplier answers about an order, with the feature `accounts`. [Compute](../compute/README.md#03-price_and_quota) and [filesystems](../../storage/volumes/README.md#071-prices_and_limits) return one for each order.

- `estimate` and `limits` are futures. Each reads its part of the answer once you await it, and `read` awaits both together
- Neither fails. What could not be read, or what nobody states, is a gap in the `Partial<Price>` or in the `Partial<Quota>`
- Limits have each quota the order takes from. `Quota::is_exceeded` says that one lacks room for it, and `headroom` how many such orders fit
- `Quote::new` takes readings that may fail, of one quota, an option or a `Partial`
- `quotas::QuotaDemand::of` adds up what orders take from the same quotas

## [06]-[ADD_A_SUPPLIER]

Implement `PriceList` for the prices of another company and `Billing` for its charges, with the feature `accounts`. Both take an account of your own, as in the [accounts package](../accounts/README.md#06-add_a_supplier).

- `PriceList::read` returns the products of a query with their prices on a day, and `PriceList::cache` names the cache that keeps them
- `UnitPrice::listed` reads tiers, their currency and units such as `Hrs`, `1 GiB/Hour`, `ITEM_PER_SECOND` or `GB`
- Tell `listed` what the list means by `GB`. It returns `None` for what gives no price
- Put what identifies a product into `Product::attributes`, and `None` into `Product::regions` when every region pays the same
- `Query::selects` applies region and terms where the supplier's API cannot
- `Billing::charges` returns the charges of a period as a stream. End no stream at a row nobody can read, and return its error in its place
- Errors of the kind `Unsupported` name what your supplier never reports
- `billing_account_id`, `balances` and `subscriptions` are empty unless your supplier has them
