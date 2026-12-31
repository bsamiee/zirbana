use core::num::NonZero;

use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, Location, Lookup, ObjectReference, Observation, Provider, ProviderError, Resource, Supplier, hostinger};
use zirbana_accounts_tests::{Internet, Objects, Outcome, accounts};
use zirbana_compute::Compute;
use zirbana_compute::machines::{self, BootDisk, Launch, Machine, NetworkAttachment, Size};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const OWNER: Uuid = Uuid::from_u128(7);

pub(crate) const ZONE: &str = "compute/v1/projects/shop/zones/us-central1-a";

pub(crate) const WEB: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/web";

pub(crate) async fn account(provider: Provider, internet: &Internet) -> Outcome<Box<dyn Compute>> {
    let account: Box<dyn Compute> = match provider {
        Provider::Aws => Box::new(accounts::aws(internet, "eu-central-1").await),
        Provider::Azure => Box::new(azure()?),
        Provider::Digitalocean => Box::new(accounts::digitalocean(Some("fra1"))?),
        Provider::Google => Box::new(google()?),
        Provider::Hostinger => Box::new(machines::hostinger::Account::new(hostinger::Client::connect("token")?, NonZero::new(521))),
        Provider::Incus => Box::new(accounts::incus(internet)?),
        _ => return Err(format!("{provider} has no stand-in").into()),
    };
    Ok(account)
}

pub(crate) fn azure() -> Result<zirbana_accounts::azure::Subscription, ProviderError> { accounts::azure(Some("shop"), Some("West Europe")) }

pub(crate) fn google() -> Outcome<zirbana_accounts::google::Project> { accounts::google("shop", Location { region: None, zone: Some("us-central1-a".to_owned()) }) }

pub(crate) fn server(id: &str) -> ObjectReference { ObjectReference::new::<Machine>(Identity { id: id.to_owned(), immutable: "7000".to_owned() }, Some(OWNER)) }

pub(crate) fn owned<T: Resource>(found: &Observation<T>) -> ObjectReference { ObjectReference::new::<T>(found.identity.clone(), Some(OWNER)) }

pub(crate) async fn found<T: Resource>(supplier: &dyn Supplier<T>, id: &str) -> Outcome<Observation<T>> { supplier.read(Lookup::Id(id)).await?.ok_or_else(|| format!("{id} is gone").into()) }

pub(crate) fn stock_azure(objects: &mut Objects, id: &str, properties: &Value) {
    let (collection, name) = id.rsplit_once('/').unwrap_or_default();
    let resource = json!({ "id": id, "name": name, "location": "westeurope", "etag": "1", "tags": { "owning-request": OWNER }, "properties": properties });
    objects.stock(collection.rsplit('/').next().unwrap_or_default(), id.trim_start_matches('/'), &resource);
}

pub(crate) struct OwnedRequest {
    pub(crate) size: Size,
    pub(crate) launch: Box<dyn Launch>,
    pub(crate) network: Option<NetworkAttachment>,
}

impl OwnedRequest {
    pub(crate) fn new(size: &str, launch: impl Launch) -> Self { Self { size: Size::Named(size.to_owned()), launch: Box::new(launch), network: None } }

    pub(crate) fn request(&self) -> machines::Request<'_> {
        machines::Request {
            name: "web",
            size: &self.size,
            boot: BootDisk::default(),
            network: self.network.as_ref(),
            user: "deploy",
            public_key: "ssh-ed25519 AAAA web",
            port: NonZero::new(2222),
            launch: self.launch.as_ref(),
        }
    }
}
