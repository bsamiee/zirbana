use core::{assert_matches, num::NonZero};

use serde_json::json;
use zirbana_accounts::{Provider, ProviderError, openbao::Client};
use zirbana_accounts_tests::{Answers, Outcome, online};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_pinned_entry_uses_the_listed_mount_and_never_substitutes_a_newer_version() -> Outcome {
    let vault = Answers(|request| {
        let entry = request.uri().path() == "/proxy/v1/team/kv/data/services/api";
        let selected = request.headers().get("X-Vault-Namespace").is_some_and(|namespace| namespace == "production");
        let metadata = match request.uri().query()? {
            "version=1" => None,
            "version=2" | "version=3" => Some(json!({ "version": 3 })),
            _ => return None,
        };
        (entry && selected).then(|| json!({ "data": { "data": { "PORT": "5432" }, "metadata": metadata } }))
    });
    online(vault, async |_| {
        let client = Client::connect("https://vault.example/proxy".parse()?, "trial")?;
        let read = async |revision| client.secret("team/kv/", "services/api", NonZero::new(revision), Some("production")).await;
        let requested = 3;
        let current = read(requested).await?.ok_or("the pinned version is missing")?;
        assert_eq!(current.version.as_deref().map(str::parse::<u64>).transpose()?, Some(requested));
        assert_matches!(read(1).await, Err(ProviderError::Unusable { provider: Provider::OpenBao, .. }));
        assert_matches!(read(2).await, Err(ProviderError::Unusable { provider: Provider::OpenBao, .. }));
        Ok(())
    })
}

#[test]
fn a_non_string_secret_leaves_no_decoder_diagnostic_in_the_failure() -> Outcome {
    let vault = Answers(|_| Some(json!({ "data": { "data": { "PIN": 127_493 }, "metadata": { "version": 1 } } })));
    online(vault, async |_| {
        let client = Client::connect("https://vault.example".parse()?, "trial")?;
        let read = client.secret("kv", "services/api", None, None).await;
        assert_matches!(read, Err(ProviderError::Unusable { provider: Provider::OpenBao, .. }));
        Ok(())
    })
}
