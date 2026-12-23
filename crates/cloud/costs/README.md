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
use jiff::civil::date;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;
use zirbana_costs::charges::digitalocean::BillingAccount;
use zirbana_costs::charges::{BillingProvider, Statement};

pub async fn november(token: &str) -> Result<Statement, ProviderError> {
    let account = BillingAccount { client: Client::connect(token)? };
    account.read(date(2026, 11, 1)..date(2026, 12, 1)).await
}
```

`Statement` holds the charges of the period, the account's balances and subscriptions where the provider reports them, and warnings for rows or pages it left incomplete. `charges::BillingAccount` holds any provider's account behind one type, and any other `BillingProvider`.

Google Cloud statements report the project ID, linked billing account and billing status. Charge rows for linked accounts require the project's BigQuery billing export.

## [02]-[READ_PRICES]

`prices::google::Skus` lists the SKUs of a Google Cloud service with their price tiers, filtered by region and quoted in a chosen currency.
