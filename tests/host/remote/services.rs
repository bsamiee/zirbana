use core::array;
use core::assert_matches;
use core::iter;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeMap;

use aws_sdk_s3::primitives::ByteStream;
use itertools::Itertools;
use tokio::time::sleep;
use url::Url;
use zirbana::daemon::HostDuty;
use zirbana::literal;
use zirbana::reference::Segment;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, ArchiveDeletion, BackupSchedule, Copies, ResourceKind, RouteTarget, Unnamed, Visibility, app, backups, bucket, identity, image, instance, kv, place, postgres, route};
use zirbana_deployment::continuity::Backups;
use zirbana_object_storage::{Endpoint, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_valkey::PORT;

use super::reach::CURL;
use crate::support::deployment::{Deployment, HOST, RECEIPT_RESOLUTION, servers};
use crate::support::programs::{client, httpd, idle, tenant};
use crate::support::services::recorded_port;
use crate::support::stores::{Answer, Tenant, bucket_of, holding};
use crate::support::{BUSYBOX, Invocation};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn apps_on_the_same_servers_are_refused_repaired_and_released_alone_and_one_that_left_loses_its_logins_but_no_data_with_the_state() -> Outcome {
    const MISTAKEN: &str = "CREATE TABLE kept (mark missing_type);";
    const REPAIRED: &str = "CREATE TABLE kept (mark text PRIMARY KEY);";
    const IMPOSSIBLE: &str = "CREATE TABLE kept (mark text PRIMARY KEY, cost integer NOT NULL);";
    let shop = Deployment::start("shared").await?;
    let [machine] = &shop.machines;
    let web = |word: &str| tenant("web").processes("serve", httpd(word).port(8080));
    let reduced = app("blog", image(BUSYBOX)).resources("db", postgres().structure("./sql")).processes("serve", idle());
    let blog = reduced.clone().resources("cart", kv()).resources("files", bucket(Unnamed));
    let desk = app("desk", image(BUSYBOX)).resources("login", identity()).processes("serve", idle());
    let serving = |web: &App| shop.serving(web.select("serve"), machine);
    let declaring = |web: &App| shop.backend().apps(web).environments(serving(web).instances(servers()));
    let programs = async || -> Outcome<BTreeMap<String, String>> {
        let apps = machine.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::App(_)));
        Ok(apps.map(|(address, id)| (address.to_string(), id)).collect())
    };

    let (first, next) = (web("first"), web("next"));
    let signing_in = serving(&first).instances(servers()).routes(route(RouteTarget::identity()).visibility(Visibility::Private));
    shop.write("sql/kept.sql", MISTAKEN)?;
    shop.declare(&shop.backend().apps([&first, &blog, &desk]).environments(signing_in))?;
    let refused = shop.apply().await?;
    assert!(refused.failures().iter().any(|failure| failure.contains("app:blog/database:db")), "{refused:?}");
    assert!(refused.withheld().contains("app:desk/process:serve") && refused.withheld().iter().all(|address| !address.starts_with("app:web")), "{refused:?}");
    assert_eq!((&refused.outcome.released, machine.served(HOST).await?.as_str()), (&[literal!(Name, "web")].into(), "first"), "{refused:?}");
    let released = programs().await?;
    assert_eq!(released.keys().collect_vec(), [1, 2].map(|copy| format!("app:web/process:serve/replica:{copy}")).each_ref(), "neither of the other two runs");

    shop.write("sql/kept.sql", REPAIRED)?;
    let repaired = shop.apply().await?;
    let of_the_third = repaired.failures().iter().filter(|failure| failure.starts_with("instance:identity")).count();
    assert_eq!((repaired.outcome.released.contains("blog"), of_the_third), (true, repaired.failures().len()), "what no deployment can run stays refused alone: {repaired:?}");
    let (blogs, others): (BTreeMap<_, _>, BTreeMap<_, _>) = programs().await?.into_iter().partition(|(address, _)| address.starts_with("app:blog/"));
    assert_eq!((blogs.len(), others), (1, released), "the repair of one app replaces nothing of its neighbor and does not start the third");
    let state = shop.state().await?;
    let [stayed, left] = [Tenant::recorded(&state, "web")?.through(machine).await?, Tenant::recorded(&state, "blog")?.through(machine).await?];
    stayed.write("stayed").await?;
    left.write("before").await?;

    shop.write("sql/kept.sql", IMPOSSIBLE)?;
    shop.declare(&declaring(&next).apps(&reduced))?;
    shop.engine(&["apply", "production", "app:web"]).text().await?;
    assert_eq!((machine.served(HOST).await?.as_str(), left.read().await?), ("next", holding(["before"; 3])), "a changed schema and two withdrawn resources of an app that was not selected");
    left.write("left").await?;

    shop.lose_state()?;
    shop.deploy(&declaring(&next)).await?;
    let recovered = shop.state().await?;
    let [current, administrator] = [Tenant::recorded(&recovered, "web")?.through(machine).await?, Tenant::administrator(&machine.docker, &recovered, "web", "blog").await?.through(machine).await?];
    assert_eq!(left.read().await?, array::repeat(Answer::Refused), "logins of the app that left");
    assert_eq!([administrator.read().await?, current.read().await?], [holding(["left"; 3]), holding(["stayed"; 3])], "data of the app that left, and of its neighbor on the same servers");
    current.write("served").await?;
    assert_eq!(machine.served(HOST).await?, "next", "the neighbor answers at its address");

    let [rows, keys, files] = servers();
    shop.declare(&shop.backend().apps(&next).environments(serving(&next).instances([rows, keys.settings("dir", "/elsewhere"), files.settings("s3.config", "/elsewhere")])))?;
    let refused = shop.review().await?.failures;
    let named = [("instance:keys", "dir"), ("instance:files", "s3.config")].map(|(server, option)| refused.iter().any(|failure| failure.contains(server) && failure.contains(option)));
    assert_eq!(named, [true; 2], "a plan names each server that was given an option of the engine: {refused:?}");
    Ok(())
}

#[tokio::test]
async fn a_scheduled_archive_brings_the_latest_rows_back_after_retention_removed_the_others() -> Outcome {
    let (shop, stored) = Deployment::on("scheduled", ["web", "vault"]).await?.with_archives().await?;
    let ([web, vault], servers, schedule) = (&shop.machines, servers(), BackupSchedule::new("1d", "1ms"));
    let docs = tenant("docs").resources("cart", kv().copies(Copies::new().omit("session:*"))).processes("serve", idle());
    let places = iter::chain([place(&docs).on(web)], servers.each_ref().map(|server| place(server).on(web)));
    let backup = backups(bucket_of(&stored)).schedule(&schedule).sanitized(&schedule).deletion(ArchiveDeletion::new("ARCHIVE_DELETE").on(vault));
    shop.deploy(&shop.backend().apps(&docs).environments(shop.production().instances(&servers).place(places).backup(backup))).await?;
    let docs = Tenant::recorded(&shop.state().await?, "docs")?.through(web).await?;

    docs.write("first").await?;
    shop.perform(web, HostDuty::Backup)?;
    sleep(RECEIPT_RESOLUTION).await;
    docs.write("latest").await?;
    shop.perform(web, HostDuty::Backup)?;
    docs.write("lost").await?;
    shop.perform(vault, HostDuty::BackupPrune)?;
    let kept = shop.archives().await?;
    assert_eq!(kept.iter().map(|archive| archive.subject.name.as_str()).sorted().collect_vec(), ["0", "bucket", "docs_db"], "retention keeps one archive of each source the schedule covers");
    let latest = kept.iter().find(|archive| archive.subject.name == "docs_db").ok_or("the schedule left no archive of the database")?;
    shop.restore(&[&latest.subject.to_string(), &latest.id.to_string()]).text().await?;
    assert_eq!(docs.read().await?, holding(["latest", "lost", "lost"]), "the database that was restored, and the stores beside it");

    shop.perform(web, HostDuty::BackupSanitized)?;
    let sanitized = shop.answer::<Backups>(&["backup", "list", "production", "--sanitized"]).await?;
    assert_eq!(sanitized.archives().map(|archive| archive.subject.service.as_str()).collect_vec(), ["app:docs/kv:cart"], "resources that state `copies`");
    Ok(())
}

#[tokio::test]
async fn an_app_reaches_the_keys_and_the_bucket_of_another_machine_over_an_open_network_with_tls_and_signed_addresses_also_without() -> Outcome {
    const SETS: &str = r#"valkey-cli -e -u "$ZIRBANA_CART_URL" --cacert "$ZIRBANA_CART_AUTHORITY" set "${ZIRBANA_CART_PREFIX}seen" yes"#;
    const UNTRUSTING: &str = r#"valkey-cli -e -u "$ZIRBANA_CART_URL" ping"#;
    const UNENCRYPTED: &str = r#"valkey-cli -e -u "redis://${ZIRBANA_CART_URL#rediss://}" ping"#;
    const GIVEN: &str = "printenv ZIRBANA_FILES_ENDPOINT ZIRBANA_FILES_BUCKET ZIRBANA_FILES_ACCESS_KEY_ID ZIRBANA_FILES_SECRET_ACCESS_KEY";
    let shop = Deployment::on("encrypted", ["web", "store"]).await?;
    let [web, store] = &shop.machines;
    let carts = client("carts", ServiceEngine::Valkey).resources("cart", kv()).processes("serve", idle());
    let reader = app("reader", image(CURL)).resources("files", bucket(Unnamed)).processes("serve", idle());
    let servers = [(ResourceKind::Kv, "keys"), (ResourceKind::Bucket, "files")].map(|(kind, name)| instance(kind, name));
    let places = iter::chain([&carts, &reader].map(|app| place(app).on(web)), servers.each_ref().map(|server| place(server).on(store)));
    shop.deploy(&shop.backend().apps([&carts, &reader]).environments(shop.production().networks(shop.office()).instances(&servers).place(places))).await?;

    let running = web.copy(carts.address()).await?;
    let ask = |script: &str| web.exec(&["docker", "exec", &running, "sh", "-c", script]);
    assert_eq!(ask(SETS)?, "OK", "a client that trusts the environment");
    for (client, script, refusal) in [("one that does not", UNTRUSTING, "certificate verify failed"), ("one without TLS", UNENCRYPTED, "I/O error")] {
        assert_matches!(ask(script), Err(refused) if refused.to_string().contains(refusal), "{client}");
    }
    let plain = shop.state().await?.services.instances.values().find_map(|server| recorded_port(server, PORT).ok()).ok_or("the key-value server has no recorded port")?;
    let reached = [(store, Ipv4Addr::LOCALHOST), (web, store.address())].map(|(machine, address)| machine.reaches(format_args!("{address}:{plain}")));
    assert_eq!(reached, [true, false], "the port without TLS serves programs of its own machine alone");

    let given = web.inside(reader.address(), GIVEN).await?;
    let [endpoint, bucket, id, secret] = given.lines().collect_array().ok_or_else(|| format!("the app lacks a part of its bucket: {given}"))?;
    let endpoint = endpoint.parse::<Url>()?;
    assert_eq!((endpoint.scheme(), endpoint.host_str()), ("https", Some(store.address().to_string().as_str())), "what the app gets for a bucket behind an open network");
    let port = endpoint.port().and_then(|port| port.try_into().ok()).ok_or("the bucket has no port")?;
    let opened = |address: String| Endpoint::new(&address, REGION).open(AccessKey { id, secret, session_token: None });
    let (beside, across) = (opened(format!("http://127.0.0.1:{}", store.forward(port).await?))?, opened(format!("http://{}:{port}", store.address()))?);
    beside.s3().put_object().bucket(bucket).key("word").body(ByteStream::from_static(b"ochre")).send().await?;
    let (signed, _) = across.object(bucket, "word").signed_address(Duration::from_mins(5)).await?;
    for address in [&signed, &signed.replacen("http", "https", 1)] {
        let visit = format!(r#"curl --silent --show-error --fail --max-time 10 --cacert "$ZIRBANA_FILES_AUTHORITY" '{address}'"#);
        assert_eq!(web.inside(reader.address(), &visit).await?, "ochre", "{address}");
    }

    let held = store.components().await?;
    shop.converge().await?;
    assert_eq!(store.components().await?, held, "the certificates stay, and so do their servers");
    Ok(())
}
