use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, future::ready, iter, iter::repeat_n, time::Duration};
use std::{env, ffi::OsString, io, os::unix::fs::PermissionsExt, sync::Arc, time::SystemTime};

use aws_credential_types::{Credentials, credential_fn::provide_credentials_fn, provider::SharedCredentialsProvider};
use futures::future::join;
use jiff::Timestamp;
use object_store::ObjectStoreExt;
use rstest::rstest;
use serde_json::{Value, json};
use temp_env::with_vars;
use tempfile::TempDir;
use zirbana_accounts::object_store::{Bucket, Service};
use zirbana_accounts::{Provider, ProviderError, aws, aws_sdk, aws_sdk::AccessKey, azure, fail_fast, google};
use zirbana_accounts_tests::{Answers, Cloud, Outcome, Unplugged, online};

use crate::fixtures::{answer, serve};

// --- [VALUES] --------------------------------------------------------------------------

const STORAGE: &str = "https://storage.azure.com/.default";
const VAULT: &str = "https://vault.azure.net/.default";

// --- [TYPES] ---------------------------------------------------------------------------

struct Computer(TempDir);

impl Computer {
    fn with_azure_cli(answer: &str) -> io::Result<Self> {
        let home = Self(tempfile::tempdir()?);
        let refresh = json!({ "type": "authorized_user", "client_id": "trial", "client_secret": "trial", "refresh_token": "trial" }).to_string();
        let profile = "[default]\nsso_start_url = https://trial.awsapps.com/start\nsso_region = us-west-2\nsso_account_id = 123456789012\nsso_role_name = Developer\nregion = us-west-2\n";
        let command = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{answer}\n", home.0.path().join("calls").display());
        for (name, text) in [(".aws/config", profile), (".config/gcloud/application_default_credentials.json", &refresh), ("bin/az", &command)] {
            let file = home.0.path().join(name);
            file.parent().map_or(Ok(()), fs_err::create_dir_all)?;
            fs_err::write(&file, text)?;
        }
        fs_err::set_permissions(home.0.path().join("bin/az"), PermissionsExt::from_mode(0o755))?;
        Ok(home)
    }

    fn uses<T>(&self, work: impl FnOnce() -> T) -> T {
        let programs = env::join_paths(iter::once(self.0.path().join("bin")).chain(env::split_paths(&env::var_os("PATH").unwrap_or_default()))).ok();
        with_vars([("HOME", Some(OsString::from(self.0.path()))), ("PATH", programs)], work)
    }

    fn scopes(&self) -> io::Result<Vec<String>> {
        let calls = fs_err::read_to_string(self.0.path().join("calls"))?;
        Ok(calls.lines().filter_map(|call| call.split_once("--scope ")).map(|(_, scope)| scope.to_owned()).collect())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn aws_credentials() -> Result<(), ProviderError> {
    let config = aws::connect(aws::Credential::Environment, Some("us-west-2")).await;
    aws_sdk::credentials(Provider::Aws, &config).await.map(drop)
}

async fn azure_token() -> Result<(), ProviderError> { azure::Client::connect(azure::Credential::Environment, None)?.token(STORAGE).await.map(drop) }

async fn google_token() -> Result<(), ProviderError> { google::Client::connect(google::Credential::ApplicationDefault)?.token().await.map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::an_sso_session_that_is_gone(Answers(|_| None), aws_credentials, Some(Provider::Aws))]
#[case::the_azure_cli_without_an_account(Answers(|_| None), azure_token, Some(Provider::Azure))]
#[case::a_refresh_token_google_refuses(Answers(|_| None), google_token, Some(Provider::Google))]
#[case::a_token_server_out_of_reach(Unplugged, google_token, None)]
fn a_failed_login_is_ended_only_where_somebody_has_to_sign_in_again(
    #[case] cloud: impl Cloud + 'static,
    #[case] issue: impl AsyncFn() -> Result<(), ProviderError>,
    #[case] want: Option<Provider>,
) -> Outcome {
    let computer = Computer::with_azure_cli("echo 'no subscription found' >&2; exit 1")?;
    computer.uses(|| {
        online(cloud, async |_| {
            let failure = issue().await.err().ok_or("a credential without a login")?;
            assert_eq!(failure.signed_out(), want, "{failure:?}");
            Ok(())
        })
    })
}

#[test]
fn the_azure_cli_is_asked_once_per_scope() -> Outcome {
    let computer = Computer::with_azure_cli(r#"echo '{"accessToken":"token","tokenType":"Bearer","expires_on":4102444800}'"#)?;
    computer.uses(|| {
        online(Answers(|_| None), async |_| {
            let client = azure::Client::connect(azure::Credential::Environment, None)?;
            let (first, second) = join(client.token(STORAGE), client.token(STORAGE)).await;
            assert_eq!([first?, second?], ["token", "token"]);
            client.token(VAULT).await?;
            client.credential().get_token(&[STORAGE], None).await?;
            Ok(())
        })
    })?;
    assert_eq!(computer.scopes()?, [STORAGE, VAULT]);
    Ok(())
}

#[test]
fn a_missing_login_is_asked_for_once_while_failing_fast() -> Outcome {
    let computer = Computer::with_azure_cli("exit 1")?;
    computer.uses(|| {
        online(Answers(|_| None), async |_| {
            let client = azure::Client::connect(azure::Credential::Environment, None)?;
            let group = "https://management.azure.com/subscriptions/trial/resourceGroups/shop".parse()?;
            let read = async || client.find::<Value>(&group).await.err().and_then(|refused| refused.signed_out());
            assert_eq!(fail_fast(async { [read().await, read().await] }).await, [Some(Provider::Azure); 2]);
            Ok(())
        })
    })?;
    assert_eq!(computer.scopes()?.len(), 1, "{:?}", computer.scopes()?);
    Ok(())
}

// --- [BUCKETS]

#[rstest]
#[case::that_ends_in_minutes(Some(Duration::from_mins(4)), 2)]
#[case::that_ends_in_an_hour(Some(Duration::from_hours(1)), 1)]
#[case::that_lasts(None, 1)]
#[tokio::test]
async fn an_s3_bucket_renews_a_credential_shortly_before_its_end(#[case] lifetime: Option<Duration>, #[case] want: usize) -> Outcome {
    let (server, requests) = serve(repeat_n(answer("404 Not Found", ""), 2))?;
    let endpoint = format!("http://{}", server.url([])?.authority());
    let key = AccessKey { id: "testing", secret: "testing", session_token: None };
    let ending = lifetime.map(|left| SystemTime::try_from(Timestamp::now() + left)).transpose()?;
    let issued = Arc::new(AtomicUsize::new(0));
    let issuing = Arc::clone(&issued);
    let issuer = provide_credentials_fn(move || {
        issuing.fetch_add(1, Ordering::Relaxed);
        ready(Ok(Credentials::new("testing", "testing", Some("session".to_owned()), ending, "cases")))
    });
    let config = key.config(&endpoint, "us-east-1").credentials_provider(SharedCredentialsProvider::new(issuer)).build();
    let bucket = Bucket { service: Service::S3 { region: "us-east-1".to_owned(), config: config.into() }, ..Bucket::s3(Provider::S3Compatible, &endpoint, "us-east-1", key, "media") };
    let store = bucket.object_store(None)?;
    for _ in 0..2 {
        assert_matches!(store.get(&"report".into()).await, Err(object_store::Error::NotFound { .. }));
    }
    assert_eq!((issued.load(Ordering::Relaxed), requests()?), (want, 2));
    Ok(())
}
