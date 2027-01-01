use rcgen::{KeyPair, PKCS_RSA_SHA256};
use serde_json::json;
use url::Url;
use zirbana_accounts::{Location, ProviderError, aws, aws_sdk::AccessKey, azure, digitalocean, google, incus, neon};

use crate::proxy::{Internet, Outcome};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn aws(internet: &Internet, region: &str) -> aws::Account {
    let key = AccessKey { id: "testing", secret: "testing", session_token: None };
    let account = aws::Account::connect(aws::Credential::Key(key), Some(region)).await;
    aws::Account::new(&account.config().to_builder().endpoint_url(&internet.address).build(), Location { region: Some(region.to_owned()), zone: None })
}

pub fn azure(group: Option<&str>, region: Option<&str>) -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription::new(client, "prod", group, Location { region: region.map(str::to_owned), zone: None }))
}

pub fn digitalocean(region: Option<&str>) -> Result<digitalocean::Team, ProviderError> { digitalocean::Team::connect("token", region) }

pub fn google(project: &str, location: Location) -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(&google_key(project)?))?;
    Ok(google::Project::new(client, project, location))
}

pub fn incus(internet: &Internet) -> Outcome<incus::Project> {
    let project = incus::Project::new(reqwest::Client::new(), Url::parse(&internet.address)?, "default")?;
    Ok(incus::Project { pool: Some("default".to_owned()), ..project })
}

pub fn neon(region: Option<&str>) -> Result<neon::Account, ProviderError> { neon::Account::connect("token", region) }

pub fn google_key(project: &str) -> Outcome<String> {
    let key = KeyPair::generate_for(&PKCS_RSA_SHA256)?.serialize_pem();
    Ok(json!({ "type": "service_account", "project_id": project, "client_email": format!("deploy@{project}.iam.gserviceaccount.com"), "private_key_id": "1", "private_key": key }).to_string())
}
