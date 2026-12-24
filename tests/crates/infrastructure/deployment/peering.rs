use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;

use itertools::Itertools;
use jiff::Timestamp;
use serde_json::{Value, json};
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Project};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_deployment::retirement::report::{self, Outcome};
use zirbana_deployment::retirement::{Retirement, Selection, plan};
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Files, Holder, StateFailure};

// --- [VALUES] --------------------------------------------------------------------------

const NETWORKS: [&str; 4] = ["apps", "data", "media", "ops"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Open,
    Confirmed,
    Refused,
    Removed,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn definition(networks: &[&str], peerings: &[[&str; 2]]) -> Result<Document, DocumentError> {
    let networks = networks.iter().enumerate().map(|(index, name)| {
        let peers = peerings.iter().filter(|[from, _]| from == name).map(|[_, to]| format!("network:{to}")).collect_vec();
        json!({"id": format!("network:{name}"), "blocks": [format!("10.{index}.0.0/16")], "peers": peers, "provider": {"aws.vpc": {"region": "eu-west-1", "credential": "UNSET"}}})
    });
    let document = json!({"schema": env!("CARGO_PKG_VERSION"), "backend": "tools", "environments": [{"id": "environment:production", "networks": networks.collect_vec()}]});
    Project::from_json(document.to_string().as_bytes()).map(Project::into_document)
}

async fn withdrawn(peerings: &[([&str; 2], Request)], document: &Document) -> Result<Retirement, Box<dyn Error>> {
    let (home, environment, started) = (tempfile::tempdir()?, Name::try_new("production")?, Timestamp::now());
    let host = Host { root: home.path().to_owned(), home: home.path().to_owned(), path: OsString::new(), engine: Engine::read(env::current_exe()?)?, auth_config: None, doppler_token: None, started };
    let store = ClaimStore::new(Files::new(EngineHome::User(&host.home).path(Location::Directory(Directory::Store))), &document.backend, None);
    let holder = Holder { user: "ann".into(), host: "laptop".into(), program: "zirbana 0.1.0".into(), command: "apply production".into(), started };
    let recorded = definition(&NETWORKS, &peerings.iter().map(|(pair, _)| *pair).collect_vec())?;
    let networks = NETWORKS.iter().map(|name| Ok((OperationTarget::VirtualNetwork(Name::try_new(*name)?), Request::Confirmed)));
    let connections = peerings.iter().map(|([network, peer], request)| Ok((OperationTarget::Peering { network: Name::try_new(*network)?, peer: Name::try_new(*peer)? }, *request)));
    let requests = networks.chain(connections).collect::<Result<Vec<_>, InvalidValue>>()?;
    let claim = store.open(&environment, &holder).await?;
    claim
        .update(|draft| {
            let revision = Revision::new(started);
            draft.contents.declared = recorded.environment(&environment).cloned().map(Box::new);
            draft.begin_release(DeploymentIdentity { revision, fingerprint: Fingerprint::of(&"checkout-a")? }, OperationAction::Apply, None, started)?;
            let journal = draft.journal_mut();
            requests.into_iter().try_for_each(|(target, request)| {
                let id = OperationId { revision, target, action: if request == Request::Removed { OperationAction::Retire } else { OperationAction::Create } };
                let identity = journal.intend(&id, started, None)?.to_string();
                match request {
                    Request::Open => Ok(()),
                    Request::Confirmed => journal.complete(&id, NativeReceipt::ProviderAllocation { identity, receipt: Value::Null }, started),
                    Request::Refused => journal.finish(&id, OperationOutcome::Rejected { reason: "peering limit".into() }, started),
                    Request::Removed => journal.complete(&id, NativeReceipt::Removed, started),
                }
            })?;
            draft.abandon_release(started);
            Ok::<_, StateFailure>(())
        })
        .await?;
    claim.release().await?;
    Ok(Box::pin(plan(&Run::new("retire", started), document, &environment, &host, Selection::Obsolete { data: BTreeSet::new() })).await?)
}

fn endpoints(target: &OperationTarget) -> Option<(&str, Option<&str>)> {
    match target {
        OperationTarget::VirtualNetwork(network) => Some((network.as_ref(), None)),
        OperationTarget::Peering { network, peer } => Some((network.as_ref(), Some(peer.as_ref()))),
        _ => None,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_peering_is_obsolete_once_neither_network_declares_it() -> Result<(), Box<dyn Error>> {
    let document = definition(&NETWORKS, &[["apps", "ops"], ["ops", "data"]])?;
    let retirement = withdrawn(&[(["apps", "data"], Request::Open), (["apps", "ops"], Request::Open), (["data", "ops"], Request::Open)], &document).await?;
    assert_matches!(retirement.outcomes(), [Outcome::Kept { target, .. }] if endpoints(target) == Some(("apps", Some("data"))), "{retirement}");
    Ok(())
}

#[tokio::test]
async fn networks_stay_while_a_peering_may_still_connect_them() -> Result<(), Box<dyn Error>> {
    let peerings = [(["apps", "data"], Request::Open), (["data", "ops"], Request::Confirmed), (["apps", "media"], Request::Refused), (["media", "ops"], Request::Removed)];
    let retirement = withdrawn(&peerings, &definition(&[], &[])?).await?;
    let kept = retirement.outcomes().iter().filter_map(|outcome| if let Outcome::Kept { target, .. } = outcome { endpoints(target) } else { None });
    let unavailable = retirement.outcomes().iter().filter_map(|outcome| if let Outcome::Unavailable { location: report::Location::Native(target), .. } = outcome { endpoints(target) } else { None });
    assert_eq!(kept.sorted().collect_vec(), [("apps", None), ("apps", Some("data")), ("data", None), ("ops", None)], "{retirement}");
    assert_eq!(unavailable.sorted().collect_vec(), [("data", Some("ops")), ("media", None)], "{retirement}");
    Ok(())
}
