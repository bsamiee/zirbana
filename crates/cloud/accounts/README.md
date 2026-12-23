# [PROVIDER_ACCOUNTS]

`zirbana-accounts` opens authenticated clients of cloud and hosting providers from credentials given as values. It reads no configuration file of its own, reports each failure with its request, status and provider code, and tells a rejected change from one whose outcome is unknown.

Each provider is a feature: `aws`, `azure`, `cloudflare`, `digitalocean`, `google`, `hostinger` and `incus`. `aws-pricing` reads the AWS price list and `google-compute` follows Compute Engine operations. No feature is on by default.

## [01]-[USE]

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;

pub async fn team(token: &str) -> Result<Option<String>, ProviderError> {
    let account = Client::connect(token)?.account().await?;
    Ok(account.team().map(str::to_owned))
}
```

## [02]-[ACCOUNTS]

- `aws::connect` takes an access key and region, or uses the SDK's credential chain. It returns the configuration every AWS SDK client accepts
- `azure::Client` accepts an access token, a client secret, a workload identity or an ambient credential
- `azure::Credential::WorkloadIdentity` takes the tenant ID, client ID and projected token file path
- `azure::Client::connect` takes an authority host or reads `AZURE_AUTHORITY_HOST` and uses its Resource Manager endpoint and token scope
- `google::Client` takes a service account, an external account or application default credentials
- `google::Client::open` builds a Google Cloud SDK client once and shares it, and `cached` shares any other value
- `cloudflare::Client`, `digitalocean::Client` and `hostinger::Client` take an API token
- `incus::Client` connects over a Unix socket or over HTTPS with a client certificate
- `http::Client` sends JSON requests to any other API with the same retries and errors. `http::pages` follows its pages and refuses a repeated one

## [03]-[OUTCOMES]

`ProviderError::rejected` is true when the provider refused a change or never received it. It is false when a change may have taken effect, and the resource should be read before the change is sent again.

`Operation` holds the receipt of a change a provider finished later. Store it as JSON and pass it to the client that returned it. `Progress` reports it as pending, finished or expired.
