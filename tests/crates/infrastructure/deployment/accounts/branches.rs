use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use uuid::{Uuid, uuid};
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Identity, ObjectReference, Owner, Supplier, neon};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, connected};
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::branches::ArchiveServer;
use zirbana_deployment::state::work::servers::HostedServer;
use zirbana_deployment::state::work::{Infrastructure, Outputs, Supplied};
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};

use super::{ORDER, apply, standing};
use crate::environments::Checkout;

// --- [VALUES] --------------------------------------------------------------------------

const PREVIEW: Uuid = uuid!("7e2d8f14-3b90-4a57-8c61-5d0f9e3a2b46");

const COPIES: &str = "old-sea-7/br-old-sea-7";

const FORMER: &str = "old-sea-7/br-former-1";

const ARCHIVE: &str = "old-sea-7/br-archive-2";

const RESOURCE: &str = "db-3934be502d0e7e78ab297d50";

// --- [FIXTURES] ------------------------------------------------------------------------

fn copies(objects: &mut Objects) {
    objects.stock("projects", "projects/old-sea-7", &json!({ "id": "old-sea-7", "name": Owner::name("copies-production", ORDER), "region_id": "aws-eu-central-1" }));
    let [root, former, archive] = [COPIES, FORMER, ARCHIVE].map(|id| id.rsplit_once('/').map_or(id, |(_, branch)| branch));
    for (branch, parent) in [(root, None), (former, Some(root)), (archive, Some(root))] {
        let place = format!("projects/old-sea-7/branches/{branch}");
        let stated = json!({ "id": branch, "project_id": "old-sea-7", "name": Owner::name("archive-main", ORDER), "parent_id": parent, "default": parent.is_none() });
        objects.stock("branches", &place, &stated);
        objects.stock("databases", &format!("{place}/databases/neondb"), &json!({ "branch_id": branch }));
        objects.stock("endpoints", &format!("projects/old-sea-7/endpoints/ep-{branch}"), &json!({ "id": format!("ep-{branch}"), "project_id": "old-sea-7", "branch_id": branch }));
    }
}

fn offering() -> Value { json!({ "neon.postgres": { "region": "aws-eu-central-1", "size": { "min": 0.25, "max": 2 } } }) }

fn archives() -> Value { json!({ "app:shop/database:db": { "archive": PREVIEW, "captured": "2026-12-28T03:00:00Z", "database": "shop_db" } }) }

fn server(id: &str) -> ObjectReference { ObjectReference::new::<Server>(Identity { id: id.to_owned(), immutable: id.to_owned() }, Some(ORDER)) }

fn with_neon(run: impl FnOnce(&dyn Supplier<Server>, &Runtime) -> Outcome) -> Outcome {
    temp_env::with_var("NEON_API_KEY", Some("token"), || {
        connected(Shelf::neon(copies), |_, runtime| {
            let account = neon::Account::new(neon::Client::connect("token")?, None, Some("aws-eu-central-1".to_owned()));
            run(&account, runtime)
        })
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_interrupted_preview_goes_on_with_a_branch_of_its_archive_that_ends_with_it() -> Outcome {
    with_neon(|servers, runtime| {
        let expires = Timestamp::from_second((Timestamp::now() + SignedDuration::from_hours(7 * 24)).as_second())?;
        let recorded = |state: &mut Snapshot, at| {
            let branch = json!({
                "environment": "production", "offering": offering(), "major": 18, "archive": server(ARCHIVE), "archives": archives(), "expires": expires, "longest": "30d"
            });
            let order = json!({ "instance": "main", "resource": RESOURCE, "provider": offering(), "major": 18, "consumers": [], "origin": {}, "branch": branch });
            let request = Request { id: PREVIEW, at, action: Action::Create, work: HostedServer::deserialize(order)?.into(), basis: None, .. };
            state.records.insert("instance:main/runtime".parse()?, Record { latest: Some(request), .. });
            Ok(())
        };
        let instance = json!({ "id": "instance:main", "service": "postgres", "hosted": offering() });
        let trial = runtime.block_on(Checkout::recorded(json!({ "instances": [instance] }), recorded))?;
        let intended = runtime.block_on(trial.intended())?;
        let applied = runtime.block_on(async { apply(trial.plan(&intended).await?).await });
        let address = "instance:main/runtime".parse::<Address>()?;
        let state = runtime.block_on(trial.state())?;
        let ordered = state.object(&address).ok_or_else(|| format!("no server is recorded: {applied:?}"))?;
        let server = runtime.block_on(servers.require(ordered))?.observed;
        assert_eq!((server.parent.as_deref(), server.expires_at), (Some(ARCHIVE), Some(expires)), "server that shares the storage of the archive");
        Ok(())
    })
}

#[test]
fn destroy_removes_each_archive_branch_before_the_server_it_stands_on() -> Outcome {
    with_neon(|servers, runtime| {
        let recorded = |state: &mut Snapshot, at| {
            let ordered = |id: &str, branch: Value| -> Outcome<Record<Infrastructure>> {
                let order = ArchiveServer::deserialize(json!({ "resource": "copies", "offering": offering(), "major": 18, "branch": branch }))?;
                Ok(standing(at, order.into(), Outputs::ArchiveServer(Supplied { object: server(id), origin: Origin::Create, details: () })))
            };
            let root = "services/backup".parse::<Address>()?;
            for (name, id) in [("archive-1", FORMER), ("archive-2", ARCHIVE)] {
                let branch = ordered(id, json!({ "root": server(COPIES), "instance": "main", "archives": archives() }))?;
                let branch = branch.map(|request| Request { references: BTreeSet::from([root.clone()]), ..request });
                state.records.insert(format!("{root}/snapshot:{name}").parse()?, branch);
            }
            state.records.insert(root, ordered(COPIES, Value::Null)?);
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({}), recorded))?;
        let settled = runtime.block_on(trial.destroy(&[]))?;
        let left = [COPIES, FORMER, ARCHIVE].map(server);
        let left = left.iter().map(|held| Ok(runtime.block_on(servers.recorded(held))?.is_some())).collect::<Outcome<Vec<_>>>()?;
        assert_eq!((settled.iter().filter(|settled| **settled == Settlement::Removed).count(), left), (3, vec![false; 3]), "{settled:?}");
        Ok(())
    })
}
