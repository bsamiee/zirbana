# Secret stores

`zirbana-secret-stores` reads the secrets of an environment from a hosted secret store. Values are `SecretString`, and the response body is erased after decoding.

Stores are features. `doppler` covers Doppler. No feature is on by default.

## Use

```toml
[dependencies]
secrecy = "0.10"
zirbana-secret-stores = { version = "0.0.0", features = ["doppler"] }
```

```rust
use secrecy::SecretString;
use zirbana_secret_stores::SecretStoreError;
use zirbana_secret_stores::doppler::Client;

pub async fn database_url(token: &SecretString) -> Result<Option<SecretString>, SecretStoreError> {
    let mut secrets = Client::connect(token)?.download("shop", "production").await?;
    Ok(secrets.remove("DATABASE_URL"))
}
```

`SecretStoreError::Missing` reports a scope the store does not have. `SecretStoreError::OtherScope` reports a token bound to another project or config than the one requested.
