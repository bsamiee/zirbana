use core::error::Error;
use std::collections::BTreeSet;

use zirbana::values::View;
use zirbana_declarations::{Process, ProcessHandle, ResourceKind, Unnamed, app, backend, bucket, container, environment, instance, json, machine, node, postgres, queue, route, ssh};
use zirbana_project_tests::document;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_handle_has_the_address_of_its_declaration_in_the_document_and_guesses_none() -> Result<(), Box<dyn Error>> {
    let (db, media, web, main) = (postgres(), bucket("media"), machine("web", ssh("web.internal")), instance(ResourceKind::Postgres, "main"));
    let shop = app("shop", node("shop")).processes("web", Process::new().port(3000)).processes("work", Process::new()).resources("db", &db).resources("files", &media);
    let site = app("site", node("site")).resources("db", &db);
    let live = environment("live").machines(&web).instances(&main);
    let document = document(&backend("studio").apps([&shop, &site]).environments(&live))?;

    let addresses = [shop.address(), shop.select("work").address(), shop.select(&db).address()?, site.select(&db).address()?, media.address()?, web.address(), main.address(), live.address()];
    assert_eq!(addresses, ["app:shop", "app:shop/process:work", "app:shop/database:db", "app:site/database:db", "bucket:media", "machine:web", "instance:main", "environment:live"]);
    let view = View { document: &document, environment: document.environments.first() };
    let declared = view.declarations().into_iter().map(|declaration| declaration.address.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(&BTreeSet::from(addresses) - &declared, BTreeSet::new(), "addresses the document lacks");

    let only = ProcessHandle::from(&shop);
    assert_eq!([db.address().ok(), only.address().ok()], [None, None], "a request of two apps, and the only process of an app with two");
    Ok(())
}

#[test]
fn everything_no_document_can_say_is_refused_at_its_place_in_one_error() -> Result<(), Box<dyn Error>> {
    let (db, both, alone) = (postgres(), postgres(), postgres());
    let several = app("several", node("api")).processes("web", Process::new().port(1)).processes("admin", Process::new().port(2));
    let api = app("api", node("api"))
        .resources("db", &db)
        .resources("one", &both)
        .resources("two", &both)
        .resources("jobs", queue(Unnamed).database(&alone))
        .resources("mail", queue(Unnamed).database(&both))
        .env("NOWHERE", alone.url())
        .env("STRANGE", several.select(&db).url())
        .env("ENDLESS", json(f64::INFINITY));
    let web = app("web", node("web")).resources("db", &db);
    let live = environment("live").containers(container("search", "i").env("URL", db.url())).routes(route(&several));
    let refused = backend("studio").apps([api, web, several]).environments(live).document().err().ok_or("accepted what no document can say")?.to_string();
    let places = refused.lines().filter_map(|line| line.strip_prefix(file!())?.split('`').nth(1)).collect::<BTreeSet<_>>();
    let wanted = [
        "apps[0].env.ENDLESS.json.value",
        "apps[0].env.NOWHERE",
        "apps[0].env.STRANGE",
        "apps[0].resources.jobs.queue.database",
        "apps[0].resources.mail.queue.database",
        "environments[0].containers[0].env.URL",
        "environments[0].routes[0].target",
    ];
    assert_eq!(places, BTreeSet::from(wanted), "{refused}");
    Ok(())
}
