use std::collections::BTreeSet;
use std::sync::Arc;

use object_store::path::Path;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Segment};
use zirbana::{Document, Project, project::Version};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::FailureClass;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::rotation::{Requested, rotate};
use zirbana_deployment::state::Snapshot;
use zirbana_state::{Files, Partition, Scope, StateFailure};

use crate::environments::{Checkout, holder};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEFrGTZGIBXlo14kHzAQ8/8DxTdT92uxYu+4pHZ7LpVu";

// --- [FIXTURES] ------------------------------------------------------------------------

fn document(environments: &Value) -> Outcome<Document> {
    let declared = json!({ "schema": Version::VERSION, "backend": "tools", "environments": environments });
    Ok(Project::from_json(&serde_json::to_vec(&declared)?)?.into_document())
}

fn declared(machine: &Name, host: &str) -> Value { json!({ "id": format!("machine:{machine}"), "capacity": { "ssh": { "host": host } } }) }

impl Checkout {
    async fn is_login_shared(&self, environment: &Name, machine: Name) -> Outcome<bool> {
        let machine = Address::from(Segment::Machine(machine));
        let requested = Requested { addresses: BTreeSet::from([machine.clone()]), ..Requested::default() };
        let rotated = Box::pin(rotate(&Run::new("rotate", self.host.started), &self.document, &self.host, environment, requested)).await;
        match rotated {
            Ok((receipt, _)) => Ok(receipt.unsupported.into_keys().eq([machine])),
            Err(failure) if failure.class() == FailureClass::Refused => Ok(false),
            Err(failure) => Err(failure.into()),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::by_the_login_of_its_next_apply(json!([{ "id": "machine:api", "capacity": { "ssh": { "host": "web.example.com", "user": "deploy" } } }]), "root", true)]
#[case::by_no_login_before_its_first_apply(json!([]), "deploy", false)]
#[tokio::test]
async fn a_server_known_by_its_host_key_is_shared_through_every_login_of_its_machine(#[case] applied: Value, #[case] next: &str, #[case] is_shared: bool) -> Outcome {
    let staging = |machines: Value| json!({ "id": "environment:staging", "machines": machines });
    let (web, next) = (literal!(Name, "web"), staging(json!([{ "id": "machine:api", "capacity": { "ssh": { "host": "web.example.com", "user": next } } }])));
    let trial = Checkout::of(document(&json!([{ "id": "environment:production", "machines": [declared(&web, "203.0.113.7")] }, next]))?)?;
    let (enrolled, api) = (Id::try_from(web.clone())?, "machine:api".parse()?);
    trial.update(|state| state.hosts.insert(enrolled, HOST_KEY.to_owned())).await?;
    let applied = document(&json!([staging(applied)]))?.environments.pop().ok_or("the applied definition holds no environment")?;
    let claim = trial.store.open(&literal!(Name, "staging"), Scope::everything(), &holder()).await?;
    claim
        .update(|state| {
            state.declared = Some(Box::new(applied));
            Ok::<_, StateFailure>(state.hosts.insert(api, HOST_KEY.to_owned()))
        })
        .await?;
    claim.release().await?;
    assert_eq!(trial.is_login_shared(&trial.environment, web).await?, is_shared);
    Ok(())
}

#[rstest]
#[case::by_their_host_key(Some(HOST_KEY), true)]
#[case::and_never_itself(None, false)]
#[tokio::test]
async fn a_preview_finds_the_servers_that_production_recorded(#[case] recorded: Option<&str>, #[case] is_shared: bool) -> Outcome {
    let (web, preview) = (literal!(Name, "web"), literal!(Name, "pr-7"));
    let (standing, passing) = (declared(&web, "203.0.113.7"), declared(&preview, "web.example.com"));
    let mut document = document(&json!([{ "id": "environment:production", "machines": [standing] }, { "id": "environment:pr-7", "machines": [passing] }]))?;
    document.environments.iter_mut().filter(|named| *named.id.name() == preview).for_each(|named| named.preview = true);
    let trial = Checkout::of(document)?;
    let web = Id::try_from(web)?;
    trial.update(|state| state.hosts.extend(recorded.map(|key| (web, key.to_owned())))).await?;

    let root = Path::from(trial.document.backend.as_ref()).join(".previews").join(preview.as_ref());
    let state = Partition { store: Arc::new(Files::new(EngineHome::User(&trial.host.home).path(Location::Store))), root, .. };
    let claim = state.claim::<Address, Snapshot>(Scope::everything(), &holder()).await?;
    let mut enrolled = Snapshot::default();
    enrolled.hosts.insert(preview.clone().try_into()?, HOST_KEY.to_owned());
    claim.set(Segment::Machine(preview.clone()).into(), Some(enrolled)).await?;
    claim.release().await?;
    assert_eq!(trial.is_login_shared(&preview, preview.clone()).await?, is_shared);
    Ok(())
}
