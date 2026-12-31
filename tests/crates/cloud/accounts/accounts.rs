use rcgen::{KeyPair, PKCS_RSA_SHA256};
use serde_json::json;
use url::Url;
use zirbana_accounts::{Location, ProviderError, aws, aws_sdk::AccessKey, azure, digitalocean, google, incus, neon};

use crate::proxy::{Internet, Outcome};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn aws(internet: &Internet, region: &str) -> aws::Account {
    let key = AccessKey { id: "testing", secret: "testing", session_token: None };
    let config = aws::connect(aws::Credential::Key(key), Some(region)).await.into_builder().endpoint_url(&internet.address).build();
    aws::Account::new(&config, Location { region: Some(region.to_owned()), zone: None })
}

pub fn azure(group: Option<&str>, region: Option<&str>) -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription::new(client, "prod", group, Location { region: region.map(str::to_owned), zone: None }))
}

pub fn digitalocean(region: Option<&str>) -> Result<digitalocean::Team, ProviderError> { Ok(digitalocean::Team::new(digitalocean::Client::connect("token")?, region.map(str::to_owned))) }

pub fn google(project: &str, location: Location) -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(&google_key(project)?))?;
    Ok(google::Project::new(client, project, location))
}

pub fn incus(internet: &Internet) -> Outcome<incus::Project> {
    let client = incus::Client::new(reqwest::Client::new(), Url::parse(&internet.address)?, "default")?;
    Ok(incus::Project::new(client, Some("default".to_owned())))
}

pub fn neon(region: Option<&str>) -> Result<neon::Account, ProviderError> { Ok(neon::Account::new(neon::Client::connect("token")?, None, region.map(str::to_owned))) }

pub fn google_key(project: &str) -> Outcome<String> {
    let key = KeyPair::generate_for(&PKCS_RSA_SHA256)?.serialize_pem();
    Ok(json!({ "type": "service_account", "project_id": project, "client_email": format!("deploy@{project}.iam.gserviceaccount.com"), "private_key_id": "1", "private_key": key }).to_string())
}
