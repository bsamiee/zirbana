#![cfg(target_os = "linux")]

use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana_accounts::Refusal;
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_secret_stores::doppler::Client;

// --- [FIXTURES] ------------------------------------------------------------------------

fn doppler(request: &Request<Bytes>) -> Option<Value> {
    let is_signed = request.headers().get("authorization").is_some_and(|token| token == "Bearer dp.st.production.1");
    let is_held = request.uri().path() == "/v3/configs/config/secrets/download" && !request.uri().query()?.contains("config=gone");
    (is_signed && is_held).then(|| json!({ "DATABASE_URL": "postgres://db", "DOPPLER_CONFIG": "production", "DOPPLER_ENVIRONMENT": "production", "DOPPLER_PROJECT": "shop" }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_config_of_the_token("shop", "production", Ok(Some("postgres://db")))]
#[case::a_config_nobody_made("shop", "gone", Ok(None))]
#[case::a_config_the_token_does_not_belong_to("shop", "staging", Err(Refusal::Invalid("the token belongs to another config")))]
#[case::a_project_the_token_does_not_belong_to("blog", "production", Err(Refusal::Invalid("the token belongs to another config")))]
fn a_store_answers_for_the_config_that_was_asked(#[case] project: &str, #[case] config: &str, #[case] want: Result<Option<&str>, Refusal>) -> Outcome {
    online(Answers(doppler), async |_| {
        let read = Client::connect(&"dp.st.production.1".into())?.download(project, config).await;
        let found = read.map(|secrets| secrets.and_then(|held| held.get("DATABASE_URL").map(SecretString::expose_secret).map(str::to_owned)));
        assert_eq!(found.map_err(|error| error.refusal()), want.map(|held| held.map(str::to_owned)).map_err(Some));
        Ok(())
    })
}
