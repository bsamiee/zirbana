use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana_accounts::{ProviderError, Refusal, doppler::Client};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};

// --- [FIXTURES] ------------------------------------------------------------------------

fn download(request: &Request<Bytes>) -> Option<Value> {
    let is_authorized = request.headers().get("authorization").is_some_and(|token| token == "Bearer dp.st.production.1");
    let is_available = request.uri().path() == "/v3/configs/config/secrets/download" && !request.uri().query()?.contains("config=gone");
    (is_authorized && is_available).then(|| json!({ "DATABASE_URL": "postgres://db", "DOPPLER_CONFIG": "production", "DOPPLER_ENVIRONMENT": "production", "DOPPLER_PROJECT": "shop" }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::matching_config("shop", "production", Ok(Some("postgres://db")))]
#[case::missing_config("shop", "gone", Ok(None))]
#[case::wrong_config("shop", "staging", Err(Refusal::Invalid("the token belongs to another config")))]
#[case::wrong_project("blog", "production", Err(Refusal::Invalid("the token belongs to another config")))]
fn download_matches_the_requested_project_and_config(#[case] project: &str, #[case] config: &str, #[case] want: Result<Option<&str>, Refusal>) -> Outcome {
    online(Answers(download), async |_| {
        let read = Client::connect("dp.st.production.1")?.download(project, config).await;
        let url = read.as_ref().map(|secrets| secrets.as_ref()?.get("DATABASE_URL").map(SecretString::expose_secret));
        assert_eq!(url.map_err(ProviderError::refusal), want.map_err(Some), "{project}/{config}");
        Ok(())
    })
}
