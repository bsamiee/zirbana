use core::error::Error;

use zirbana_accounts::Location;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::Service;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) async fn account() -> Result<Account, Box<dyn Error>> { Ok(account_at(&Service::moto()?.url()).await) }

pub(crate) async fn account_at(address: &str) -> Account {
    let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-west-2")).await;
    Account::new(&config.into_builder().endpoint_url(address).build(), Location { region: Some("us-west-2".to_owned()), zone: None })
}
