use core::error::Error;

use zirbana_accounts::Location;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_docker_tests::cloud;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) async fn started() -> Result<Account, Box<dyn Error>> {
    let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("us-west-2")).await;
    Ok(Account::new(&config.into_builder().endpoint_url(cloud()?).build(), Location { region: Some("us-west-2".to_owned()), zone: None }))
}
