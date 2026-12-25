# [SECRET_STORES]

`zirbana-secret-stores` reads all secrets of one environment from a hosted store. The one store is Doppler, behind the feature `doppler`. No feature is on by default, and without one the crate is empty. It needs a nightly Rust toolchain and a Tokio runtime with I/O enabled.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["full"] }
zirbana-secret-stores = { version = "0.0.0", features = ["doppler"] }
```

```rust
use secrecy::{ExposeSecret, SecretString};
use zirbana_secret_stores::doppler::Client;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = SecretString::from(std::env::var("DOPPLER_TOKEN")?);
    let secrets = Client::connect(&token)?.download("shop", "production").await?.ok_or("Doppler has no such config")?;
    let url = secrets.get("DATABASE_URL").ok_or("DATABASE_URL is not in the config")?;
    println!("DATABASE_URL has {} characters", url.expose_secret().len());
    Ok(())
}
```

Your token only has to read the config. `connect` sends nothing, so a wrong token shows at the first `download`.

- `download` returns `None` when Doppler answers that the project or config does not exist
- Service tokens belong to one config, which Doppler returns whatever you ask for. `download` refuses the values of another one
- Doppler adds `DOPPLER_PROJECT`, `DOPPLER_CONFIG` and `DOPPLER_ENVIRONMENT` to the values. Leave them out when you pass the map on
- Each call reads the present values. Nothing is cached, and nothing tells you of a later change
- Lost answers, status 429 and passing server errors are repeated up to three times before you get the error
- Values are `SecretString`. Debug output hides them, and their memory is erased when they are dropped

[Security](../../../docs/design/security.md#01-secrets) describes how a deployment uses Doppler.
