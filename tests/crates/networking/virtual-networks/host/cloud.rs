use core::error::Error;
use std::io;

use aws_types::SdkConfig;
use zirbana_accounts::aws::{Credential, connect};
use zirbana_docker_tests::cloud;
use zirbana_virtual_networks::Outcome;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) async fn started() -> Result<SdkConfig, Box<dyn Error>> {
    let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("us-west-2")).await;
    Ok(config.into_builder().endpoint_url(cloud()?).build())
}

pub(crate) fn ready<T>(outcome: Outcome<T>) -> io::Result<T> {
    match outcome {
        Outcome::Ready(value) => Ok(value),
        Outcome::Pending { operation, .. } => Err(io::Error::other(format!("{operation} is still running"))),
    }
}
