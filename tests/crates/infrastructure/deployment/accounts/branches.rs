use std::collections::BTreeMap;
use std::sync::Arc;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts::{ObjectReference, Owner};
use zirbana_accounts_tests::{Objects, Outcome, Shelf};
use zirbana_declarations::{Environment, environment, json};
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::state::work::branches::{ArchiveServer, BranchedArchive, ServerBranch};
use zirbana_deployment::state::work::servers::{HostedServer, ServerCopy};
use zirbana_managed_databases::servers::{CopyMethod, Point, Server};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;

use super::{DATABASES, copied, hosted_server, main, scaled, tools};
use crate::environments::{Checkout, OWNER, bought, naming, object, request};
use crate::supplied;

// --- [VALUES] --------------------------------------------------------------------------

const PREVIEW: Uuid = Uuid::from_u128(8);

const BRANCHES: &str = "projects/copies/branches";

// --- [FIXTURES] ------------------------------------------------------------------------

fn at_neon(production: Environment, run: impl AsyncFnOnce(&Shelf, Checkout) -> Outcome) -> Outcome {
    let shelf = Arc::new(Shelf::neon(|objects: &mut Objects| {
        objects.stock("projects/copies", &json!({ "name": Owner::name("copies-production", OWNER), "region_id": "aws-eu-central-1" }));
        for (branch, parent) in [("root", None), ("former", Some("root")), ("archive", Some("root"))] {
            let stated = json!({ "project_id": "copies", "name": Owner::name("archive-main", OWNER), "parent_id": parent, "default": parent.is_none() });
            objects.stock(&format!("{BRANCHES}/{branch}"), &stated);
            objects.stock(&format!("{BRANCHES}/{branch}/databases/neondb"), &json!({ "branch_id": branch }));
            objects.stock(&format!("projects/copies/endpoints/ep-{branch}"), &json!({ "project_id": "copies", "branch_id": branch }));
        }
    }));
    supplied(Arc::clone(&shelf), async || run(&shelf, Checkout::declaring(&tools(production))?).await)
}

fn server(branch: &str) -> ObjectReference { object::<Server>(None, &format!("copies/{branch}")) }

fn archives() -> Outcome<BTreeMap<Address, BranchedArchive>> {
    let archive = BranchedArchive { archive: PREVIEW, captured: "2026-12-28T03:00:00Z".parse()?, database: "shop_db".to_owned() };
    Ok([("app:shop/database:db".parse()?, archive)].into())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_interrupted_preview_goes_on_with_a_branch_of_its_archive_that_ends_with_it() -> Outcome {
    at_neon(environment("production").instances(main().hosted(scaled())), async |shelf, checkout| {
        let expires = Timestamp::from_second((Timestamp::now() + SignedDuration::from_hours(7 * 24)).as_second())?;
        let order = HostedServer { resource: "db-3934be502d0e7e78ab297d50".to_owned(), ..hosted_server(main().hosted(scaled()))? };
        let (offering, major) = (order.provider.clone(), order.major);
        let branch = ServerBranch { environment: literal!(Name, "production").into(), offering, major, archive: server("archive"), archives: archives()?, expires, longest: Some("30d".parse()?) };
        checkout.place(DATABASES, Request { id: PREVIEW, ..request(Action::Create, HostedServer { branch: Some(branch), ..order }) }).await?;
        let stocked = shelf.change(|objects| objects.rows(BRANCHES).map(|(place, _)| place.clone()).collect_vec());
        let applied = checkout.apply().await?;
        let made = shelf
            .change(|objects| objects.rows(BRANCHES).filter(|(place, _)| !stocked.contains(place)).map(|(_, branch)| [&branch["parent_id"], &branch["expires_at"]].map(Clone::clone)).collect_vec());
        assert_eq!(made, [[json!("archive"), json!(expires)]], "a branch shares the storage of its archive: {:?}", applied.outcome);
        Ok(())
    })
}

#[test]
fn destroy_removes_each_archive_branch_before_the_server_it_stands_on() -> Outcome {
    at_neon(environment("production"), async |shelf, checkout| {
        const ROOT: &str = "services/backup";
        let HostedServer { provider: offering, major, .. } = hosted_server(main().hosted(scaled()))?;
        let copy = copied(server("root"), CopyMethod::Branch, Point::Latest);
        let branched = ServerCopy { resource: "archive-main".to_owned(), instance: literal!(Name, "main").into(), offering: offering.clone(), major, copy, archives: archives()? };
        checkout.place(ROOT, Request::completed(ArchiveServer { resource: "copies".to_owned(), offering, major }, bought(server("root"), ()))).await?;
        for branch in ["former", "archive"] {
            let made = Request { references: [ROOT.parse()?].into(), ..Request::completed(branched.clone(), bought(server(branch), ())) };
            checkout.place(&format!("{ROOT}/snapshot:{branch}"), made).await?;
        }
        let settled = checkout.remove(naming(&[])?).await?.outcomes;
        let removed = settled.iter().filter(|outcome| outcome.settlement == Settlement::Removed).count();
        assert_eq!((removed, shelf.change(|objects| objects.rows("projects").count())), (3, 0), "{settled:?}");
        Ok(())
    })
}
