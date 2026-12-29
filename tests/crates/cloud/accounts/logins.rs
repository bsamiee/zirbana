use core::{assert_matches, iter};
use std::{env, ffi::OsString, io, os::unix::fs::PermissionsExt};

use futures::future::join;
use rstest::rstest;
use serde_json::{Value, json};
use temp_env::with_vars;
use tempfile::TempDir;
use zirbana_accounts::{Location, Provider, ProviderError, aws, azure, fail_fast, google};
use zirbana_accounts_tests::{Answers, Outcome, Unplugged, online};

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
    aws::Account::new(&config, Location::default()).credentials().await.map(drop)
}

async fn azure_token() -> Result<(), ProviderError> { azure::Client::connect(azure::Credential::Environment, None)?.token(STORAGE).await.map(drop) }

async fn google_token() -> Result<(), ProviderError> { google::Client::connect(google::Credential::ApplicationDefault)?.token().await.map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::an_sso_session_that_is_gone(Provider::Aws, "aws sso login", aws_credentials)]
#[case::the_azure_cli_without_an_account(Provider::Azure, "az login", azure_token)]
#[case::a_refresh_token_google_refuses(Provider::Google, "gcloud auth application-default login", google_token)]
fn an_ended_login_names_its_provider_and_command(#[case] provider: Provider, #[case] command: &str, #[case] issue: impl AsyncFn() -> Result<(), ProviderError>) -> Outcome {
    let computer = Computer::with_azure_cli("echo 'no subscription found' >&2; exit 1")?;
    computer.uses(|| {
        online(Answers(|_| None), async |_| {
            assert_matches!(issue().await, Err(ProviderError::SignedOut { provider: found, remedy, .. }) if found == provider && remedy.contains(command));
            Ok(())
        })
    })
}

#[test]
fn a_token_server_out_of_reach_is_no_missing_login() -> Outcome {
    Computer::with_azure_cli("exit 1")?.uses(|| {
        online(Unplugged, async |_| {
            let lost = google_token().await.err().ok_or("a token without a connection")?;
            assert_eq!(lost.signed_out(), None, "{lost:?}");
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
