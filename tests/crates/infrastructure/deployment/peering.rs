use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;

use itertools::Itertools;
use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Project};
use zirbana::reference::{Address, Segment};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::retirement::report::{self, Outcome, Settlement};
use zirbana_deployment::retirement::{Retirement, Selection, plan};
use zirbana_deployment::state::ClaimStore;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{self, Record};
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

impl Request {
    fn record(self, address: &Address, at: Timestamp) -> Record<Address> {
        let (id, action) = (Uuid::new_v4(), if self == Self::Removed { Action::Remove } else { Action::Create });
        let object = json!({"identity": {"id": id, "immutable": id}, "owner": id});
        let outcome = match self {
            Self::Open => None,
            Self::Confirmed | Self::Removed => Some(Ok(Outputs { values: BTreeMap::from([("object".to_owned(), object)]), ..Outputs::default() })),
            Self::Refused => Some(Err("peering limit".to_owned())),
        };
        let request = record::Request {
            id,
            at,
            action,
            work: Value::Null,
            inputs: Outputs::default(),
            dependencies: match address.segments() {
                [Segment::Network(network), Segment::Peering(peer)] => BTreeSet::from([network, peer].map(|name| Segment::Network(name.clone()).into())),
                _ => BTreeSet::new(),
            },
            scope: None,
            protected: false,
            basis: None,
            receipt: None,
            outcome,
            ended: None,
        };
        if self == Self::Confirmed { Record { standing: Some(request), ..Record::default() } } else { Record { latest: Some(request), ..Record::default() } }
    }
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
    let networks = NETWORKS.iter().map(|name| Ok((format!("network:{name}").parse::<Address>()?, Request::Confirmed)));
    let connections = peerings.iter().map(|([network, peer], request)| Ok((format!("network:{network}/peering:{peer}").parse()?, *request)));
    let requests = networks.chain(connections).collect::<Result<Vec<_>, InvalidValue>>()?;
    let claim = store.open(&environment, zirbana_state::Scope::everything(), &holder).await?;
    claim
        .update(|draft| {
            draft.declared = recorded.environment(&environment).cloned().map(Box::new);
            draft.records.extend(requests.into_iter().map(|(address, request)| {
                let record = request.record(&address, started);
                (address, record)
            }));
            Ok::<_, StateFailure>(())
        })
        .await?;
    claim.release().await?;
    Ok(Box::pin(plan(&Run::new("retire", started), document, &environment, &host, Selection::Obsolete { data: BTreeSet::new() })).await?)
}

fn endpoints(address: &Address) -> Option<(&str, Option<&str>)> {
    match address.segments() {
        [Segment::Network(network)] => Some((network.as_ref(), None)),
        [Segment::Network(network), Segment::Peering(peer)] => Some((network.as_ref(), Some(peer.as_ref()))),
        _ => None,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_peering_is_obsolete_once_neither_network_declares_it() -> Result<(), Box<dyn Error>> {
    let document = definition(&NETWORKS, &[["apps", "ops"], ["ops", "data"]])?;
    let retirement = withdrawn(&[(["apps", "data"], Request::Open), (["apps", "ops"], Request::Open), (["data", "ops"], Request::Open)], &document).await?;
    assert_matches!(retirement.outcomes.as_slice(), [Outcome { target: report::Target::Resource(address), settlement: Settlement::Kept(_) }] if endpoints(address) == Some(("apps", Some("data"))), "{retirement}");
    Ok(())
}

#[tokio::test]
async fn networks_stay_while_a_peering_may_still_connect_them() -> Result<(), Box<dyn Error>> {
    let peerings = [(["apps", "data"], Request::Open), (["data", "ops"], Request::Confirmed), (["apps", "media"], Request::Refused), (["media", "ops"], Request::Removed)];
    let retirement = withdrawn(&peerings, &definition(&[], &[])?).await?;
    let kept =
        retirement.outcomes.iter().filter_map(|outcome| if let Outcome { target: report::Target::Resource(address), settlement: Settlement::Kept(_) } = outcome { endpoints(address) } else { None });
    let unavailable = retirement
        .outcomes
        .iter()
        .filter_map(|outcome| if let Outcome { target: report::Target::Resource(address), settlement: Settlement::Unavailable(_) } = outcome { endpoints(address) } else { None });
    assert_eq!(kept.sorted().collect_vec(), [("apps", None), ("apps", Some("data")), ("data", None), ("ops", None)], "{retirement}");
    assert_eq!(unavailable.sorted().collect_vec(), [("data", Some("ops")), ("media", None)], "{retirement}");
    Ok(())
}
