use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_s3::primitives::ByteStream;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::sleep;
use url::Url;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_backup::Subject;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_valkey::PORT;

use super::backups::RECEIPT_RESOLUTION;
use super::reach::CURL;
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, answering, app, internet, unrouted};
use crate::support::machines::Machine;
use crate::support::services::recorded_port;
use crate::support::stores::{Answer, Tenant, archive_store_on};
use crate::support::{Report, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Deserialize)]
struct Archives {
    archives: Vec<Archive>,
}

#[derive(Deserialize)]
struct Archive {
    id: Uuid,
    subject: Subject,
}

fn servers() -> Value { [("postgres", "rows"), ("kv", "keys"), ("bucket", "files")].map(|(service, name)| json!({ "service": service, "id": format!("instance:{name}") })).into_iter().collect() }

fn held(mark: &str) -> [Answer; 3] { [Answer::Holds(mark.to_owned()), Answer::Holds(mark.to_owned()), Answer::Holds(mark.to_owned())] }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_release_of_one_app_leaves_another_whose_declaration_changed_and_a_plan_names_options_a_server_gets_from_us() -> Result<(), Box<dyn Error>> {
    const OPTIONS: [[&str; 3]; 2] = [["kv", "instance:keys", "dir"], ["bucket", "instance:files", "s3.config"]];
    let shop = Deployment::start("beside").await?;
    let [machine] = &shop.machines;
    let sql = shop.author.path().join("sql");
    fs_err::create_dir(&sql)?;
    let structured = json!({ "db": { "postgres": { "structure": "./sql" } } });
    let declare = |version: &str, resources: &Value| {
        let web = app("web", &Tenant::resources(&json!({})), &json!({ "serve": unrouted(version) }));
        let desk = app("desk", resources, &json!({ "serve": unrouted("desk") }));
        shop.define(&json!([web, desk]), &json!({ "instances": servers() }))
    };
    fs_err::write(sql.join("kept.sql"), "CREATE TABLE kept (mark text PRIMARY KEY);")?;
    declare("before", &with(Tenant::resources(&json!({})), &structured))?;
    shop.converge().await?;
    let left = Tenant::recorded(&shop.state().await?, "desk")?.through(machine).await?;
    left.write("before").await?;

    fs_err::write(sql.join("kept.sql"), "CREATE TABLE kept (mark text PRIMARY KEY, cost integer NOT NULL);")?;
    declare("after", &structured)?;
    succeeded(shop.engine(&["apply", "production", "app:web"]).envs(internet()).output().await?)?;
    assert_eq!(left.read().await?, held("before"), "a changed schema and two withdrawn resources of an app that was not selected");
    left.write("after").await?;
    assert_eq!(left.read().await?, held("after"), "its logins still write");

    let instances = OPTIONS.map(|[service, id, option]| json!({ "service": service, "id": id, "settings": { option: "/elsewhere" } }));
    shop.define(&json!([app("web", &json!({ "cart": { "kv": {} }, "files": { "bucket": {} } }), &json!({ "serve": unrouted("web") }))]), &json!({ "instances": instances }))?;
    let Plan { failures, .. } = Plan::deserialize(shop.plan().await?)?;
    let named = OPTIONS.map(|[_, id, option]| failures.iter().any(|failure| failure.contains(id) && failure.contains(option)));
    assert_eq!(named, [true; 2], "{failures:?}");
    Ok(())
}

#[tokio::test]
async fn an_app_with_a_refused_schema_and_one_that_asks_for_sign_in_hold_back_nothing_of_their_neighbor() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("neighbor").await?;
    let [machine] = &shop.machines;
    let blog = app("blog", &json!({ "db": { "postgres": { "structure": "./sql" } } }), &json!({ "serve": unrouted("blog") }));
    let desk = app("desk", &json!({ "login": { "identity": {} } }), &json!({ "serve": unrouted("desk") }));
    let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": answering("web") }));
    let environment = json!({
        "instances": [{ "service": "postgres", "id": "instance:shared", "serves": ["app:web", "app:blog"] }],
        "routes": [{ "target": "app:web/process:serve", "visibility": "private" }, { "target": "identity", "visibility": "private" }]
    });
    shop.define(&json!([blog, desk, web]), &with(shop.routed("app:web/process:serve"), &environment))?;
    let schema = shop.author.path().join("sql");
    fs_err::create_dir(&schema)?;
    let programs = async || -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let apps = machine.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::App(_)));
        Ok(apps.map(|(address, id)| (address.to_string(), id)).collect())
    };

    fs_err::write(schema.join("posts.sql"), "create table posts (id missing_type);")?;
    let refused = shop.apply().await?;
    assert!(refused.failures.iter().any(|failure| failure.contains("app:blog/database:db")), "{refused:?}");
    assert!(refused.withheld.contains_key("app:desk/process:serve") && refused.withheld.keys().all(|address| !address.starts_with("app:web")), "{refused:?}");
    assert_eq!((&refused.released, machine.served("example.org").await?.as_str()), (&["web".to_owned()].into(), "web"), "{refused:?}");
    let released = programs().await?;
    assert!(released.keys().eq(&[1, 2].map(|copy| format!("app:web/process:serve/replica:{copy}"))), "neither of the other two runs: {released:?}");

    fs_err::write(schema.join("posts.sql"), "create table posts (id int);")?;
    let repaired = shop.apply().await?;
    let of_the_third = repaired.failures.iter().filter(|failure| failure.starts_with("instance:identity")).count();
    assert_eq!((repaired.released.contains("blog"), of_the_third), (true, repaired.failures.len()), "what no deployment can run stays refused alone: {repaired:?}");
    let (blog, others): (BTreeMap<_, _>, BTreeMap<_, _>) = programs().await?.into_iter().partition(|(address, _)| address.starts_with("app:blog/"));
    assert_eq!((blog.len(), others), (1, released), "the repair of one app replaces nothing of its neighbor and does not start the third");
    Ok(())
}

#[tokio::test]
async fn an_app_that_left_loses_its_logins_and_none_of_its_data_although_the_state_was_lost() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("left").await?;
    let [machine] = &shop.machines;
    let declare = |names: &[&str]| {
        let apps = names.iter().map(|name| app(name, &Tenant::resources(&json!({})), &json!({ "serve": unrouted(name) }))).collect::<Vec<_>>();
        shop.define(&json!(apps), &json!({ "instances": servers() }))
    };
    declare(&["web", "desk"])?;
    shop.converge().await?;
    let state = shop.state().await?;
    let [stayed, left] = [Tenant::recorded(&state, "web")?.through(machine).await?, Tenant::recorded(&state, "desk")?.through(machine).await?];
    stayed.write("stayed").await?;
    left.write("left").await?;

    declare(&["web"])?;
    fs_err::remove_dir_all(EngineHome::User(&shop.path("home")).path(Location::Store))?;
    shop.converge().await?;
    let recovered = shop.state().await?;
    let [current, administrator] = [Tenant::recorded(&recovered, "web")?.through(machine).await?, Tenant::administrator(&recovered, "web", "desk")?.through(machine).await?];
    assert_eq!(left.read().await?, [Answer::Refused, Answer::Refused, Answer::Refused], "logins of the app that left");
    assert_eq!(administrator.read().await?, held("left"), "data of the app that left");
    assert_eq!(current.read().await?, held("stayed"), "data of its neighbor on the same servers");
    current.write("served").await?;
    Ok(())
}

#[tokio::test]
async fn a_scheduled_archive_brings_the_latest_rows_back_after_retention_removed_the_others() -> Result<(), Box<dyn Error>> {
    let docs = Deployment::on("scheduled", ["web", "vault"]).await?;
    let [web, vault] = &docs.machines;
    let (endpoint, [writer, deletion], _joined) = archive_store_on(&docs.network, "archives").await?;
    let schedule = json!({ "every": "1d", "keep": "1ms" });
    let resources = with(Tenant::resources(&json!({})), &json!({ "cart": { "kv": { "copies": { "omit": ["session:*"] } } } }));
    let place = ["app:docs/process:serve", "instance:rows", "instance:keys", "instance:files"].map(|workload| json!({ "workload": workload, "on": "machine:web" }));
    let environment = json!({
        "instances": servers(), "place": place,
        "backup": {
            "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } },
            "schedule": schedule, "sanitized": schedule, "deletion": { "credential": "ARCHIVE_DELETE", "on": "machine:vault" },
        },
    });
    docs.define(&json!([app("docs", &resources, &json!({ "serve": unrouted("docs") }))]), &environment)?;
    let engine = async |arguments: &[&str]| docs.engine(arguments).envs(internet()).envs(writer).envs(deletion).output().await;
    Report::read(&engine(&["apply", "production", "--json"]).await?)?.whole()?;
    let tenant = Tenant::recorded(&docs.state().await?, "docs")?.through(web).await?;
    let ran = |machine: &Machine, duty: HostDuty| machine.exec(&["systemctl", "start", &format!("{}{duty}.service", service_prefix(&docs.project))]).map_err(|failure| format!("{duty}: {failure}"));
    let archived = async |form: &[&str]| -> Result<BTreeMap<String, Archive>, Box<dyn Error>> {
        let Archives { archives } = read(succeeded(engine(&[&["backup", "list", "production", "--json"], form].concat()).await?)?.as_bytes())?;
        let count = archives.len();
        let latest = archives.into_iter().map(|archive| (archive.subject.name.clone(), archive)).collect::<BTreeMap<_, _>>();
        (latest.len() == count).then_some(latest).ok_or_else(|| format!("{count} archives, where retention keeps one of each source").into())
    };

    tenant.write("first").await?;
    ran(web, HostDuty::Backup)?;
    sleep(RECEIPT_RESOLUTION).await;
    tenant.write("latest").await?;
    ran(web, HostDuty::Backup)?;
    tenant.write("lost").await?;
    ran(vault, HostDuty::BackupPrune)?;
    let kept = archived(&[]).await?;
    assert_eq!(kept.keys().map(String::as_str).collect::<BTreeSet<_>>(), BTreeSet::from(["0", "bucket", "docs_db"]), "the key-value store, bucket and database the schedule covers");
    let Archive { id, subject: Subject { service, name } } = kept.get("docs_db").ok_or("the schedule left no archive of the database")?;
    let until = (Timestamp::now() + SignedDuration::from_hours(1)).to_string();
    let restore = ["backup", "restore", "production", service, "--database", name, "--archive", &id.to_string(), "--keep-until", &until, "--apply"];
    succeeded(engine(&restore).await?)?;
    let [rows, cart, file] = tenant.read().await?;
    assert_eq!(
        [rows, cart, file],
        [Answer::Holds("latest".to_owned()), Answer::Holds("lost".to_owned()), Answer::Holds("lost".to_owned())],
        "the database that was restored, and the stores beside it"
    );

    ran(web, HostDuty::BackupSanitized)?;
    assert_eq!(archived(&["--sanitized"]).await?.into_values().map(|archive| archive.subject.service).collect::<Vec<_>>(), ["app:docs/kv:cart"], "resources that state `copies`");
    Ok(())
}

#[tokio::test]
async fn keys_of_an_app_on_another_machine_cross_an_open_network_encrypted_alone() -> Result<(), Box<dyn Error>> {
    const SETS: &str = r#"valkey-cli -e -u "$ZIRBANA_CART_URL" --cacert "$ZIRBANA_CART_AUTHORITY" set "${ZIRBANA_CART_PREFIX}seen" yes"#;
    const UNTRUSTING: &str = r#"valkey-cli -e -u "$ZIRBANA_CART_URL" ping"#;
    const UNENCRYPTED: &str = r#"valkey-cli -e -u "redis://${ZIRBANA_CART_URL#rediss://}" ping"#;
    const REACHES: &str = r#"exec 3<>"/dev/tcp/$0/$1""#;
    let shop = Deployment::on("encrypted", ["web", "store"]).await?;
    let [web, store] = &shop.machines;
    let client = json!({ "source": { "image": { "reference": ServiceEngine::Valkey.image().to_string() } } });
    let hold = json!({ "hold": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
    let place = [("app:web/process:hold", "machine:web"), ("instance:keys", "machine:store")].map(|(workload, on)| json!({ "workload": workload, "on": on }));
    let environment = json!({ "networks": shop.networks(), "instances": [{ "service": "kv", "id": "instance:keys" }], "place": place });
    shop.define(&json!([with(app("web", &json!({ "cart": { "kv": {} } }), &hold), &client)]), &environment)?;
    shop.converge().await?;

    let running = web.components().await?.into_iter().find(|(address, _)| matches!(address.root(), Segment::App(_))).ok_or("the app does not run")?.1;
    let plain = shop.state().await?.services.instances.values().find_map(|server| recorded_port(server, PORT).ok()).ok_or("the server has no recorded port")?;
    let ask = |script: &str| web.exec(&["docker", "exec", &running, "sh", "-c", script]);
    assert_eq!(ask(SETS)?, "OK", "a client that trusts the environment");
    for (client, script, refusal) in [("one that does not", UNTRUSTING, "certificate verify failed"), ("one without TLS", UNENCRYPTED, "I/O error")] {
        assert_matches!(ask(script), Err(refused) if refused.to_string().contains(refusal), "{client}");
    }
    let reaches = |machine: &Machine, address: Ipv4Addr| machine.exec(&["timeout", "5", "bash", "-c", REACHES, &address.to_string(), &plain.to_string()]).is_ok();
    assert_eq!([reaches(store, Ipv4Addr::LOCALHOST), reaches(web, store.address())], [true, false], "the port without TLS serves programs of its own machine alone");
    let server = store.components().await?;
    shop.converge().await?;
    assert_eq!(store.components().await?, server, "the certificate stays, and so does its server");
    Ok(())
}

#[tokio::test]
async fn a_signed_address_of_a_bucket_on_another_machine_is_good_with_and_without_tls() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::on("signed", ["web", "data"]).await?;
    let [web, data] = &shop.machines;
    let serve = json!({ "entry": ["sh", "-c", "exec sleep infinity"], "keep": { "stop": { "signal": "KILL" } } });
    let reader = json!({ "id": "app:web", "source": { "image": { "reference": CURL } }, "resources": { "files": { "bucket": {} } }, "processes": { "serve": serve } });
    let environment = json!({
        "networks": shop.networks(),
        "instances": [{ "id": "instance:files", "service": "bucket", "serves": ["app:web"] }],
        "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }, { "workload": "instance:files", "on": "machine:data" }]
    });
    shop.define(&json!([reader]), &environment)?;
    shop.converge().await?;

    let process = "app:web/process:serve".parse::<Address>()?;
    let (_, program) = web.components().await?.into_iter().find(|(address, _)| process.contains(address)).ok_or("the app does not run")?;
    let variable = async |name: &str| Ok::<_, Box<dyn Error>>(web.run(&program, &["printenv", &format!("ZIRBANA_FILES_{name}")]).await?.trim().to_owned());
    let (endpoint, bucket, authority) = (variable("ENDPOINT").await?.parse::<Url>()?, variable("BUCKET").await?, variable("AUTHORITY").await?);
    assert_eq!((endpoint.scheme(), endpoint.host_str()), ("https", Some(data.address().to_string().as_str())), "what the app gets for a bucket behind an open network");

    let (id, secret) = (variable("ACCESS_KEY_ID").await?, variable("SECRET_ACCESS_KEY").await?);
    let store = |url: &str| ObjectStorage::compatible(&Endpoint::compatible(url, REGION), AccessKey { id: &id, secret: &secret, session_token: None });
    let port = endpoint.port().and_then(|port| port.try_into().ok()).ok_or("the bucket has no port")?;
    let beside = store(&format!("http://127.0.0.1:{}", data.forward(port).await?));
    beside.s3().put_object().bucket(&bucket).key("word").body(ByteStream::from_static(b"ochre")).send().await?;
    let (signed, _) = store(&format!("http://{}:{port}", data.address())).signed_address(&bucket, "word", Duration::from_mins(5)).await?;
    let encrypted = signed.replacen("http", "https", 1);
    for address in [&signed, &encrypted] {
        let read = web.run(&program, &["curl", "--silent", "--show-error", "--fail", "--max-time", "10", "--cacert", &authority, address]).await;
        assert_eq!(read.map_err(|error| error.to_string()).as_deref(), Ok("ochre"), "{address}");
    }
    Ok(())
}
