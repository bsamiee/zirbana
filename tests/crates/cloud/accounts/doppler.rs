use core::assert_matches;

use serde_json::json;
use zirbana_accounts::{Provider, ProviderError, Refusal, doppler::Client};
use zirbana_accounts_tests::{Answers, Outcome, online};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_download_holds_the_requested_config_or_none() -> Outcome {
    let production = Answers(|request| {
        let is_authorized = request.headers().get("authorization").is_some_and(|token| token == "Bearer dp.st.production.1");
        let query = request.uri().query().filter(|_| is_authorized && request.uri().path() == "/v3/configs/config/secrets/download")?;
        let identity = if query.contains("config=unnamed") { json!({}) } else { json!({ "DOPPLER_CONFIG": "production", "DOPPLER_PROJECT": "shop", "DATABASE_URL": "postgres://db" }) };
        (!query.contains("config=gone")).then_some(identity)
    });
    online(production, async |_| {
        let client = Client::connect("dp.st.production.1")?;
        assert_matches!(client.download("shop", "production").await?, Some(values) if values.contains_key("DATABASE_URL"));
        assert_matches!(client.download("shop", "gone").await?, None);
        for (project, config) in [("shop", "staging"), ("blog", "production")] {
            assert_matches!(client.download(project, config).await, Err(ProviderError::Refused { refusal: Refusal::Invalid(_), .. }));
        }
        assert_matches!(client.download("shop", "unnamed").await, Err(ProviderError::Unusable { provider: Provider::Doppler, .. }));
        Ok(())
    })
}
