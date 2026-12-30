use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_accounts::{Location, Provider, Scope, aws, aws_sdk::AccessKey, azure, digitalocean, google};
use zirbana_accounts_tests::{Outcome, google_key};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Source};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn spec(range: &str) -> Outcome<NetworkSpec> {
    Ok(NetworkSpec { owner: Uuid::new_v4(), source: Source::Create, prefixes: BTreeSet::from([range.parse()?]), ipv6: false, subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None })
}

pub(crate) fn nat_spec(networks: &dyn Networks) -> NatSpec { NatSpec { size: (Scope::provider(networks) == Provider::Digitalocean).then_some(NonZero::<u64>::MIN), ..NatSpec::default() } }

pub(crate) fn account() -> Outcome<aws::Account> {
    let login = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-west-2"));
    let config = Builder::new_current_thread().enable_all().build()?.block_on(login);
    Ok(aws::Account::new(&config, Location { region: Some("us-west-2".to_owned()), zone: None }))
}

pub(crate) fn team() -> Outcome<digitalocean::Team> { Ok(digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()))) }

pub(crate) fn subscription() -> Outcome<azure::Subscription> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } })
}

pub(crate) fn project() -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("prod")?))?;
    Ok(google::Project { client, id: "prod".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: None } })
}
