use core::num::NonZero;

use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, Location, Lookup, ObjectReference, Observation, Provider, ProviderError, Resource, Supplier, hostinger};
use zirbana_accounts_tests::{Internet, Objects, Outcome, accounts};
use zirbana_compute::machines::{self, Launch, Machine, MachineOrder, Size};
use zirbana_compute::{Compute, LoginKey};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER: Uuid = Uuid::from_u128(7);
pub(crate) const ZONE: &str = "compute/v1/projects/shop/zones/us-central1-a";
pub(crate) const WEB: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/web";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn account(provider: Provider, internet: &Internet) -> Outcome<Box<dyn Compute>> {
    let account: Box<dyn Compute> = match provider {
        Provider::Aws => Box::new(Box::pin(accounts::aws(internet, "eu-central-1")).await),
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
    objects.stock(id, &json!({ "location": "westeurope", "tags": { "owning-request": OWNER }, "properties": properties }));
}

pub(crate) fn order(size: &str, launch: impl Launch) -> MachineOrder { MachineOrder { size: Size::Named(size.to_owned()), launch: Some(Box::new(launch)), .. } }

pub(crate) const fn request(order: &MachineOrder) -> machines::Request<'_> {
    machines::Request { name: "web", order, login: LoginKey { user: "deploy", public: "ssh-ed25519 AAAA web" }, port: NonZero::new(2222) }
}
