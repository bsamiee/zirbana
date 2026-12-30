# [CLOUD_COSTS]

`zirbana-costs` says what something costs per hour, reads the public price lists of cloud companies and the daily charges of an account. Charge fields serialize under [FOCUS](https://focus.finops.org) column names.

Sign in with [`zirbana-accounts`](../accounts/README.md). Reads leave account resources unchanged. AWS and Google Cloud bill some reads. Use the nightly Rust selected by [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[MONTHLY_TOTALS]

```toml
[dependencies]
jiff = "1"
rust_decimal = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-costs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Sum November charges by currency. Return what is missing as an error, as a total would hide it.

```rust
use std::collections::BTreeMap;
use std::error::Error;

use jiff::Timestamp;
use jiff::civil::date;
use rust_decimal::Decimal;
use zirbana_accounts::digitalocean::Client;
use zirbana_costs::charges::Billing;
use zirbana_costs::rates::Currency;

pub async fn november(token: &str) -> Result<BTreeMap<Currency, Decimal>, Box<dyn Error>> {
    let period = date(2026, 11, 1)..date(2026, 12, 1);
    let statement = Client::connect(token)?.statement(period, Timestamp::now()).await;
    if let Some(gap) = statement.failures.iter().chain(&statement.omissions).next() {
        return Err(gap.as_str().into());
    }
    let mut totals = BTreeMap::<Currency, Decimal>::new();
    for charge in statement.charges {
        *totals.entry(charge.billing_currency).or_default() += charge.billed_cost;
    }
    Ok(totals)
}
```

Periods start inclusively and end exclusively. `statement` always returns what could be read, and says what is missing:
- `Statement::failures` has each read that failed. Asking again may help
- `Statement::omissions` has what is missing without such a failure, such as charges that a supplier never reports

## [02]-[CHARGES]

Provider features are disabled by default. `Billing::statement` covers the whole account, subscription or project regardless of resource ownership.

| [INDEX] | [FEATURE]      | [ACCOUNT]                 | [DETAIL]                                                 |
| :-----: | :------------- | :------------------------ | :------------------------------------------------------- |
|  [01]   | `aws`          | `aws::Account`            | Resource for the last 14 days, region and service before |
|  [02]   | `azure`        | `azure::Subscription`     | Resource and charge type, before tax                     |
|  [03]   | `digitalocean` | `digitalocean::Client`    | Product and region, as estimates                         |
|  [04]   | `google`       | `charges::google::Export` | What your BigQuery export holds, less discounts          |
|  [05]   | `hostinger`    | `hostinger::Client`       | Subscriptions with renewal price and date, no charges    |

Credentials need these rights to read charges:
- AWS: `ce:GetCostAndUsage`, `ce:GetCostAndUsageWithResources`
- Azure: `Cost Management Reader` on the subscription
- DigitalOcean: scopes `billing:read` and `account:read`
- Google Cloud: `resourcemanager.projects.get`, `bigquery.jobs.create`, `bigquery.tables.getData`
- Hostinger: any API token, which can also buy

Hostinger returns subscription prices and names its charges as an omission. `Charge::category` distinguishes usage, purchases, taxes, credits and adjustments. Credits are negative.

- AWS bills $0.01 for each page of Cost Explorer. A statement reads up to four lists, with one page or more each
- AWS names resources only if you turn that on in the preferences of Cost Management
- Without that setting, or when the read of resources fails, charges at AWS name their region instead
- No amount is missing then, and an omission says why
- Azure and AWS state the type of a charge that is no usage in `Charge::description`, such as `Refund`
- Azure shows charges under an Enterprise or Customer Agreement only once the agreement lets account owners view them
- DigitalOcean has estimates since Billing Insights began on December 1, 2025. Earlier days are an omission
- Google Cloud has charges only in a billing export to BigQuery. Name its table in `Export::table`, or all charges are an omission
- Only the detailed export of Google Cloud names resources
- Google Cloud charges the billing account itself for support and commitments, which belong to no project. Each is an omission
- `Statement::billing_account_ids` names who pays, which is the subscription at Azure
- Google Cloud projects have more than one of these IDs after a move from one billing account to another
- Days are those of UTC. Invoices of Google Cloud count theirs in US Pacific time
- BigQuery bills each scan. Name the export table itself, as a view is scanned whole

Compare an account's first statement with its invoice. [DigitalOcean Billing Insights](https://docs.digitalocean.com/platform/billing/insights/)

## [03]-[RATES]

`Rate` is what something costs per hour in one currency, whoever sells it. `rates` and `prices` need no feature, so programs without an account can use them.

```rust
use rust_decimal::Decimal;
use zirbana_costs::prices::Estimate;
use zirbana_costs::rates::{Currency, InvalidAmount, Period, Rate};

pub fn affordable(server: &Estimate) -> Result<Option<u64>, InvalidAmount> {
    let limit = Rate::new(Decimal::from(300), Currency::USD, Period::Month)?;
    Ok(server.rate().ok().and_then(|rate| rate.count_within(limit)))
}
```

- `Rate::new` takes an amount over any `Period`, with 730 hours in a month
- Rates stay exact whatever their periods and terms, so 200 a month pays for four servers at 50
- `over` gives the amount for a period, and `hourly` rounds the one for an hour to a billionth of the currency
- `<` compares rates of one currency. Across currencies it is `false` in both directions, and `partial_cmp` is `None`
- `plus` and `sum` add up rates of one currency and fail with an `Unrated` otherwise
- `by_currency` adds up rates of any currency and returns one total for each
- `times` is what so many cost, and `split` one of so many equal parts
- `capped` states the most that a whole month costs. `over` a month or a year follows it, and every shorter period has the full price
- `count_within` is how many fit into a limit, and `None` when the limit is in another currency
- Limits per month or year count whole months, so 96 a month pays for a server at 0.14286 an hour with a cap of 96
- JSON holds `{ "amount": 300, "currency": "USD", "per": "month" }`, with the period somebody declared
- Sums over different periods are written per hour in JSON
- Capped rates also have `monthly` in JSON, which no limit takes

## [04]-[PRICES]

`Price` is one entry of a price list. Its `Charge` says how it is paid, and `Price::rate` what that is per hour:

| [INDEX] | [CHARGE]  | [EXAMPLE]                                 | [PER_HOUR]                                        |
| :-----: | :-------- | :---------------------------------------- | :------------------------------------------------ |
|  [01]   | `Usage`   | Server by the hour, disk by GiB and month | Amount, spread over its period                    |
|  [02]   | `Prepaid` | Plan at Hostinger for a month or a year   | Renewal amount, spread over the hours of its term |
|  [03]   | `Metered` | GiB sent to another zone                  | None, as it follows from use                      |

`Usage::monthly_cap` is the most that a calendar month costs at DigitalOcean. The rate has it for whole months, and an hour still has its full price. A prepaid term is due in full, also for a server that leaves early.

Without an answer, `Unrated` says why: the price is unknown, it depends on a size nobody stated, it follows from use, the supplier sells different terms and none was chosen, or the parts are charged in different currencies.

`PriceList::products` reads the on-demand products of one service. `Query::service` and `Query::terms` use the names of the supplier's own list, and `Query::region` leaves out what the region does not sell.

| [INDEX] | [FEATURE]      | [LIST]                 | [SERVICE]                             | [RIGHTS]                  |
| :-----: | :------------- | :--------------------- | :------------------------------------ | :------------------------ |
|  [01]   | `aws-prices`   | `aws::Account`         | Service code, such as `AmazonEC2`     | `pricing:GetProducts`     |
|  [02]   | `azure`        | `azure::Client`        | Service name, such as `Storage`       | No account                |
|  [03]   | `digitalocean` | `digitalocean::Client` | Product group, such as `reserved-ips` | Any token                 |
|  [04]   | `google`       | `google::Client`       | Service ID, such as `6F81-5844-456A`  | Cloud Billing API enabled |

`prices::azure::RetailPrices` reads the public list of Azure without a login. Each client reads a list once per query and day in UTC, so one that runs for weeks follows new prices. The time you pass selects among prices that start later, which Azure alone lists. AWS, DigitalOcean and Google Cloud answer with those of today.

```rust
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_costs::prices::{Estimate, PriceList, Query, azure::RetailPrices};

pub async fn address() -> Result<Estimate, ProviderError> {
    let query = Query { service: "Virtual Network", region: Some("westeurope"), terms: &[("productName", "IP Addresses")] };
    let products = RetailPrices::connect()?.products(query, Timestamp::now()).await;
    Ok(Estimate::new("a public address", &products, |product| product.has("skuName", "Standard")))
}
```

- `Estimate::new` selects one product. `omissions` say why a price is missing: no product fits, more than one does, or its rate depends on your usage
- `failures` name a list that could not be read. `Estimate::unknown` takes an error for either, and one of the kind `Unsupported` is an omission
- Add the estimates of parts that are billed beside each other, such as a server and its disk, with `Iterator::sum`
- `Estimate::rate` is what all parts cost per hour. One part without a price or by use leaves the whole unknown, so a limit on cost holds
- `Estimate::fixed` adds up the parts that cost the same at any usage, and is `None` without such a part. Show `omissions` and `failures` beside it
- `Estimate::metered` returns the prices that follow from use: per GiB of a size nobody stated, and per GiB that is read, written or sent
- `Estimate::free` is a price of 0 for what a supplier gives away. An estimate without prices means that none is known
- `Estimate::of_bytes` turns prices per GiB or GB into the price of a size
- `Estimate::times` is what so many pieces cost, such as 3 disks of that size
- Free allowances are no part of a price
- Products with other rates for other amounts have no price unless they are metered. `Metered::tiers` has those rates
- `google::Meters` adds up the rates of what Google Cloud bills in parts, such as the vCPUs and memory of a machine

Prices exclude taxes and account discounts.

## [05]-[ADD_A_SUPPLIER]

Implement `PriceList` for the prices of another company and `Billing` for its charges, with the feature `accounts`. Both take an account of your own, as in the [accounts package](../accounts/README.md#06-add_a_supplier).

- `PriceList::read` returns the products of a query with their prices on a day, and `PriceList::cache` names the cache that keeps them
- `Price::listed` reads tiers and units such as `Hrs`, `1 GiB/Hour`, `ITEM_PER_SECOND` or `GB`. Tell it what the list means by `GB`
- Put what identifies a product into `Product::attributes`, and `None` into `Product::regions` when every region pays the same
- `Query::selects` applies region and terms where the supplier's API cannot
- `Billing::entries` returns the reads of a bill as streams of charges, balances and accounts, which run side by side
- `Billing::statement` collects them into a `Statement`. An `Err` becomes a failure, and `Entry::Omission` names what your supplier never reports
