# [CLOUD_COSTS]

`zirbana-costs` says what something costs per hour, reads the public price lists of cloud companies and the daily charges of an account. Charge fields serialize under [FOCUS](https://focus.finops.org) column names.

Sign in with [`zirbana-accounts`](../accounts/README.md). Reads leave account resources unchanged. AWS and Google Cloud bill some reads. Use the nightly Rust selected by [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[MONTHLY_TOTALS]

```toml
[dependencies]
jiff = "1"
rust_decimal = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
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
    if let Some(gap) = statement.gaps.first() {
        return Err(gap.to_string().into());
    }
    let mut totals = BTreeMap::<Currency, Decimal>::new();
    for charge in statement.charges {
        *totals.entry(charge.billing_currency).or_default() += charge.billed_cost;
    }
    Ok(totals)
}
```

Periods start inclusively and end exclusively. `statement` always returns what could be read, and `Statement::gaps` says what is missing:
- `Gap::Unread` is a read that failed. Asking again may help
- `Gap::Omitted` is missing without such a failure, such as charges that a supplier never reports

Statements of more than one account add up with `Iterator::sum`, gaps included.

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

Hostinger returns subscription prices and names its charges as a gap. `Charge::category` distinguishes usage, purchases, taxes, credits and adjustments. Credits are negative.

- AWS bills $0.01 for each page of Cost Explorer. A statement reads up to four lists, with one page or more each
- AWS names resources only if you turn that on in the preferences of Cost Management
- Without that setting, or when the read of resources fails, charges at AWS name their region instead
- No amount is missing then, and a gap says why
- Azure and AWS state the type of a charge that is no usage in `Charge::description`, such as `Refund`
- Azure shows charges under an Enterprise or Customer Agreement only once the agreement lets account owners view them
- DigitalOcean has estimates since Billing Insights began on December 1, 2025. Earlier days are a gap
- Google Cloud has charges only in a billing export to BigQuery, whose table `Export::table` names. Without one, all charges are a gap
- Google Cloud’s FOCUS export has other columns and is refused. Name the standard or the detailed one
- Only the detailed export of Google Cloud names resources
- Google Cloud charges the billing account itself for support and commitments, which belong to no project. Each is a gap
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
- `plus` and `sum` add up rates of one currency and fail with an `Unrated` otherwise. A rate of 0 adds up with every currency
- `by_currency` adds up rates of any currency and returns one total for each
- `times` is what so many cost, also a fraction of one, and `split` one of so many equal parts
- `per` is the period the amount was stated for, and `free` a rate of 0
- `capped` states the most that a whole month costs. `over` a month or a year follows it, and every shorter period has the full price
- `count_within` is how many fit into a limit, and `None` when the limit is in another currency
- Limits per month or year count whole months, so 96 a month pays for a server at 0.14286 an hour with a cap of 96
- JSON holds `{ "amount": 300, "currency": "USD", "per": "month" }`, with the period somebody declared
- Sums over different periods are written per hour in JSON
- Capped rates also have `monthly` in JSON, and are read back with it. `is_capped` tells them apart, as a limit has no cap

## [04]-[PRICES]

`Price` is one entry of a price list. Its `Charge` says how it is paid, and `Price::rate` what that costs over time:

| [INDEX] | [CHARGE]  | [EXAMPLE]                                 | [RATE]                                            |
| :-----: | :-------- | :---------------------------------------- | :------------------------------------------------ |
|  [01]   | `Usage`   | Server by the hour, disk by GiB and month | Its rate. A price per GiB needs a size first      |
|  [02]   | `Prepaid` | Plan at Hostinger for a month or a year   | Renewal amount, spread over the hours of its term |
|  [03]   | `Metered` | GiB sent to another zone                  | None, as it follows from use                      |

`Charge::Usage` holds a `Rate`, and a `Measure` when that pays for a GiB or GB. At DigitalOcean the rate has the cap of a whole month, and an hour still has its full price. A prepaid term is due in full, also for a server that leaves early.

Without an answer, `Unrated` says why: the price is unknown, it follows from use or a size nobody stated, the supplier sells different terms and none was chosen, or the parts are charged in different currencies.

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

- `Estimate::new` selects one product. `gaps` say why a price is missing: no product fits, more than one does, or its rate depends on your usage
- Lists that could not be read are a `Gap::Unread`
- `Estimate::unknown` takes an error. One of the kind `Unsupported` is a `Gap::Omitted`, any other a `Gap::Unread`
- Add the estimates of parts that are billed beside each other, such as a server and its disk, with `Iterator::sum`
- `Estimate::rate` is what all parts cost per hour. One part without a price or by use leaves the whole unknown, so a limit on cost holds
- `Estimate::fixed` is what is due however much is used, and `None` without such a part or while a price is missing
- `Estimate::is_read` is `false` when a list could not be read, so asking again may give a price
- `Estimate::metered` returns the prices that follow from use: per GiB of a size nobody stated, and per GiB that is read, written or sent
- `Price::unit_price` is the amount to show for one price and what it pays for, such as 0.085 for a `GiB per month`, with the cap of a month
- `Estimate::free` is a price of 0 for what a supplier gives away
- Estimates without prices mean that none is known, and make every sum they are part of incomplete
- `Estimate::of_bytes` turns prices per GiB or GB into the price of a size
- `Estimate::times` is what so many pieces cost, such as 3 disks of that size
- Free allowances are no part of a price
- Products with other rates for other amounts have no price unless they are metered. `Charge::Metered` has those rates in `tiers`
- `google::Meters` adds up the rates of what Google Cloud bills in parts, such as the vCPUs and memory of a machine

Prices exclude taxes and account discounts.

## [05]-[ADD_A_SUPPLIER]

Implement `PriceList` for the prices of another company and `Billing` for its charges, with the feature `accounts`. Both take an account of your own, as in the [accounts package](../accounts/README.md#06-add_a_supplier).

- `PriceList::read` returns the products of a query with their prices on a day, and `PriceList::cache` names the cache that keeps them
- `Price::listed` reads tiers and units such as `Hrs`, `1 GiB/Hour`, `ITEM_PER_SECOND` or `GB`. Tell it what the list means by `GB`
- Put what identifies a product into `Product::attributes`, and `None` into `Product::regions` when every region pays the same
- `Query::selects` applies region and terms where the supplier's API cannot
- `Billing::parts` returns the reads of a bill as streams, which run side by side. Each item is a `Statement` with what one row or answer says
- `Billing::statement` adds them up and keeps the charges of the period, with a gap for each `Err`
- `Gap::Omitted` names what your supplier never reports
