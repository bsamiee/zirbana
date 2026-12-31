use std::collections::BTreeMap;
use std::sync::Arc;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::{Uuid, uuid};
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts::{ObjectReference, Owner};
use zirbana_accounts_tests::{Objects, Outcome, Shelf};
use zirbana_declarations::{environment, json};
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::state::work::branches::{ArchiveServer, BranchedArchive, ServerBranch};
use zirbana_deployment::state::work::servers::{HostedServer, ServerCopy};
use zirbana_managed_databases::servers::{CopyMethod, Point, Server};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;

use super::{copied, hosted_server, main, scaled, tools};
use crate::environments::{Checkout, OWNER, bought, naming, object, request};
use crate::supplied;

// --- [VALUES] --------------------------------------------------------------------------

const PREVIEW: Uuid = uuid!("7e2d8f14-3b90-4a57-8c61-5d0f9e3a2b46");

const PROJECT: &str = "old-sea-7";

const COPIES: &str = "br-old-sea-7";

const FORMER: &str = "br-former-1";

const ARCHIVE: &str = "br-archive-2";

// --- [FIXTURES] ------------------------------------------------------------------------

fn copies(objects: &mut Objects) {
    objects.stock("projects", &format!("projects/{PROJECT}"), &json!({ "id": PROJECT, "name": Owner::name("copies-production", OWNER), "region_id": "aws-eu-central-1" }));
    for (branch, parent) in [(COPIES, None), (FORMER, Some(COPIES)), (ARCHIVE, Some(COPIES))] {
        let place = format!("projects/{PROJECT}/branches/{branch}");
        let stated = json!({ "id": branch, "project_id": PROJECT, "name": Owner::name("archive-main", OWNER), "parent_id": parent, "default": parent.is_none() });
        objects.stock("branches", &place, &stated);
        objects.stock("databases", &format!("{place}/databases/neondb"), &json!({ "branch_id": branch }));
        objects.stock("endpoints", &format!("projects/{PROJECT}/endpoints/ep-{branch}"), &json!({ "id": format!("ep-{branch}"), "project_id": PROJECT, "branch_id": branch }));
    }
}

fn server(branch: &str) -> ObjectReference { object::<Server>(None, &format!("{PROJECT}/{branch}")) }

fn ordered() -> Outcome<HostedServer> { hosted_server(main().hosted(scaled()), &[]) }

fn archives() -> Outcome<BTreeMap<Address, BranchedArchive>> {
    let archive = BranchedArchive { archive: PREVIEW, captured: "2026-12-28T03:00:00Z".parse()?, database: "shop_db".to_owned() };
    Ok([("app:shop/database:db".parse()?, archive)].into())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_interrupted_preview_goes_on_with_a_branch_of_its_archive_that_ends_with_it() -> Outcome {
    let shelf = Arc::new(Shelf::neon(copies));
    supplied(Arc::clone(&shelf), async || {
        let expires = Timestamp::from_second((Timestamp::now() + SignedDuration::from_hours(7 * 24)).as_second())?;
        let order = HostedServer { resource: "db-3934be502d0e7e78ab297d50".to_owned(), ..ordered()? };
        let (offering, major) = (order.provider.clone(), order.major);
        let branch = ServerBranch { environment: literal!(Name, "production").into(), offering, major, archive: server(ARCHIVE), archives: archives()?, expires, longest: Some("30d".parse()?) };
        let checkout = Checkout::declaring(&tools(environment("production").instances(main().hosted(scaled()))))?;
        checkout.place("instance:main/runtime", Request { id: PREVIEW, ..request(Action::Create, HostedServer { branch: Some(branch), ..order }) }).await?;
        let applied = checkout.apply().await?;
        let made = shelf.change(|objects| {
            let place = format!("projects/{PROJECT}/branches");
            let branches = objects.rows(&place).map(|(_, branch)| branch).filter(|branch| ![COPIES, FORMER, ARCHIVE].iter().any(|stocked| branch["id"] == *stocked));
            branches.map(|branch| (branch["parent_id"].clone(), branch["expires_at"].clone())).collect_vec()
        });
        assert_eq!(made, [(json!(ARCHIVE), json!(expires))], "a branch shares the storage of its archive: {}", applied.plan);
        Ok(())
    })
}

#[test]
fn destroy_removes_each_archive_branch_before_the_server_it_stands_on() -> Outcome {
    let shelf = Arc::new(Shelf::neon(copies));
    supplied(Arc::clone(&shelf), async || {
        let (checkout, HostedServer { provider: offering, major, .. }) = (Checkout::declaring(&tools(environment("production")))?, ordered()?);
        let copy = copied(server(COPIES), CopyMethod::Branch, Point::Latest, checkout.host.started);
        let root = "services/backup";
        let branched = ServerCopy { resource: "archive-main".to_owned(), instance: literal!(Name, "main").into(), offering: offering.clone(), major, copy, archives: archives()? };
        checkout.place(root, Request::completed(ArchiveServer { resource: "copies".to_owned(), offering, major }, bought(server(COPIES), ()))).await?;
        for (name, branch) in [("archive-1", FORMER), ("archive-2", ARCHIVE)] {
            let made = Request { references: [root.parse()?].into(), ..Request::completed(branched.clone(), bought(server(branch), ())) };
            checkout.place(&format!("{root}/snapshot:{name}"), made).await?;
        }
        let settled = checkout.remove(naming(&[])?).await?;
        let removed = settled.outcomes.iter().filter(|outcome| outcome.settlement == Settlement::Removed).count();
        assert_eq!((removed, shelf.change(|objects| objects.rows("projects").count())), (3, 0), "{:?}", settled.outcomes);
        Ok(())
    })
}
