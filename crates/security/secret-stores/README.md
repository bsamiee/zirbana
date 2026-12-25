# [SECRET_STORES]

`zirbana-secret-stores` reads the secrets of an environment from a hosted secret store. Values are `SecretString`, which prints nothing and is erased when dropped.

Stores are features. `doppler` covers Doppler. No feature is on by default.

## [01]-[USE]

```toml
[dependencies]
secrecy = "0.10"
zirbana-accounts = "0.0.0"
zirbana-secret-stores = { version = "0.0.0", features = ["doppler"] }
```

```rust
use secrecy::SecretString;
use zirbana_accounts::ProviderError;
use zirbana_secret_stores::doppler::Client;

pub async fn database_url(token: &SecretString) -> Result<Option<SecretString>, ProviderError> {
    let secrets = Client::connect(token)?.download("shop", "production").await?;
    Ok(secrets.and_then(|mut held| held.remove("DATABASE_URL")))
}
```

`download` returns `None` for a config the store does not have, and refuses a token bound to another project or config than the one requested.
