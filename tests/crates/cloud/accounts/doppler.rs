use core::assert_matches;

use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, Refusal, doppler::Client};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};

// --- [FIXTURES] ------------------------------------------------------------------------

fn download(request: &Request<Bytes>) -> Option<Value> {
    let is_authorized = request.headers().get("authorization").is_some_and(|token| token == "Bearer dp.st.production.1");
    let is_available = request.uri().path() == "/v3/configs/config/secrets/download" && !request.uri().query()?.contains("config=gone");
    (is_authorized && is_available).then(|| json!({ "DATABASE_URL": "postgres://db", "DOPPLER_CONFIG": "production", "DOPPLER_ENVIRONMENT": "production", "DOPPLER_PROJECT": "shop" }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn download_matches_the_requested_project_and_config() -> Outcome {
    online(Answers(download), async |_| {
        let client = Client::connect("dp.st.production.1")?;
        assert_matches!(client.download("shop", "production").await?, Some(values) if values.contains_key("DATABASE_URL"));
        assert_matches!(client.download("shop", "gone").await?, None);
        for (project, config) in [("shop", "staging"), ("blog", "production")] {
            assert_matches!(client.download(project, config).await, Err(ProviderError::Refused { refusal: Refusal::Invalid(_), .. }));
        }
        Ok(())
    })
}

#[test]
fn a_service_token_cannot_supply_an_unidentified_config() -> Outcome {
    online(Answers(|_| Some(json!({ "DOPPLER_CONFIG": "production", "DATABASE_URL": "postgres://db" }))), async |_| {
        let read = Client::connect("dp.st.production.1")?.download("shop", "production").await;
        assert_matches!(read, Err(ProviderError::Unusable { provider: Provider::Doppler, .. }));
        Ok(())
    })
}
