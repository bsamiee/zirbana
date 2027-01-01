use core::iter;
use std::{env, ffi::OsString, io, os::unix::fs::PermissionsExt, sync::Arc};

use futures::future::join;
use rstest::rstest;
use serde_json::{Value, json};
use temp_env::with_vars;
use tempfile::TempDir;
use zirbana_accounts::{Provider, ProviderError, aws, aws_sdk, azure, fail_fast, google};
use zirbana_accounts_tests::{Answers, Loss, Outcome, online};
use zirbana_faults::{Failpoint, Fault};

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

    fn scopes(&self) -> io::Result<Vec<String>> {
        let calls = fs_err::read_to_string(self.0.path().join("calls"))?;
        Ok(calls.lines().filter_map(|call| call.split_once("--scope ")).map(|(_, scope)| scope.to_owned()).collect())
    }

    fn uses<T>(&self, work: impl FnOnce() -> T) -> T {
        let programs = env::join_paths(iter::once(self.0.path().join("bin")).chain(env::split_paths(&env::var_os("PATH").unwrap_or_default()))).ok();
        with_vars([("HOME", Some(OsString::from(self.0.path()))), ("PATH", programs)], work)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn aws_credentials() -> Result<(), ProviderError> { aws_sdk::credentials(Provider::Aws, aws::Account::connect(aws::Credential::Environment, Some("us-west-2")).await.config()).await.map(drop) }
async fn azure_token() -> Result<(), ProviderError> { azure::Client::connect(azure::Credential::Environment, None)?.token(STORAGE).await.map(drop) }
async fn google_token() -> Result<(), ProviderError> { google::Client::connect(google::Credential::ApplicationDefault)?.token().await.map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::an_sso_session_that_is_gone(Failpoint::off(), aws_credentials, Some(Provider::Aws))]
#[case::the_azure_cli_without_an_account(Failpoint::off(), azure_token, Some(Provider::Azure))]
#[case::a_refresh_token_google_refuses(Failpoint::off(), google_token, Some(Provider::Google))]
#[case::a_token_server_out_of_reach(Fault::Unreachable.at(0), google_token, None)]
fn a_failed_login_is_ended_only_where_somebody_has_to_sign_in_again(
    #[case] line: Arc<Failpoint>,
    #[case] issue: impl AsyncFn() -> Result<(), ProviderError>,
    #[case] want: Option<Provider>,
) -> Outcome {
    let computer = Computer::with_azure_cli("echo 'no subscription found' >&2; exit 1")?;
    computer.uses(|| {
        online(Answers(|_| None), async |internet| {
            let failure = internet.losing(&line, Loss::Closed, issue()).await.err().ok_or("a credential without a login")?;
            assert_eq!(failure.signed_out(), want, "{failure:?}");
            Ok(())
        })
    })
}

#[rstest]
#[case::per_scope(
    r#"echo '{"accessToken":"token","tokenType":"Bearer","expires_on":4102444800}'"#,
    async |client: &azure::Client| {
        let (first, second) = join(client.token(STORAGE), client.token(STORAGE)).await;
        assert_eq!([first?, second?], ["token", "token"]);
        client.token(VAULT).await?;
        client.credential().get_token(&[STORAGE], None).await?;
        Ok(())
    },
    &[STORAGE, VAULT]
)]
#[case::while_a_missing_login_fails_fast(
    "exit 1",
    async |client: &azure::Client| {
        let group = "https://management.azure.com/subscriptions/trial/resourceGroups/shop".parse()?;
        let read = async || client.find::<Value>(&group).await.err().and_then(|refused| refused.signed_out());
        assert_eq!(fail_fast(async { [read().await, read().await] }).await, [Some(Provider::Azure); 2]);
        Ok(())
    },
    &["https://management.core.windows.net//.default"]
)]
fn the_azure_cli_is_asked_once(#[case] answer: &str, #[case] work: impl AsyncFn(&azure::Client) -> Outcome, #[case] want: &[&str]) -> Outcome {
    let computer = Computer::with_azure_cli(answer)?;
    computer.uses(|| online(Answers(|_| None), async |_| work(&azure::Client::connect(azure::Credential::Environment, None)?).await))?;
    assert_eq!(computer.scopes()?, want);
    Ok(())
}
