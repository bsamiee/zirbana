use core::error::Error;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{login, sqlstate};

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Answer, Tenant};

// --- [FIXTURES] ------------------------------------------------------------------------

fn app(name: &str, aliases: &[&str], resources: &Value) -> Value {
    json!({ "id": format!("app:{name}"), "aliases": aliases, "source": { "node": { "path": format!("./{name}") } }, "resources": resources })
}

fn local(self_hosted: &Value, overrides: &Value) -> Value {
    let instances = [("postgres", "main"), ("kv", "kv"), ("bucket", "bucket")].map(|(service, name)| json!({ "service": service, "id": format!("instance:{name}") }));
    json!({ "selfHosted": self_hosted, "instances": instances, "overrides": overrides })
}

fn first() -> Answer { Answer::Holds("first".to_owned()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::valkey_and_seaweedfs(json!([]))]
#[case::redis_and_rustfs(json!(["redis", "rustfs"]))]
#[tokio::test]
async fn an_app_keeps_its_logins_under_a_new_name_and_loses_them_to_the_app_that_takes_its_data(#[case] self_hosted: Value) -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "takeover")?;
    let declare = |declared: Value| backend.define(&json!({ "apps": [declared], "local": local(&self_hosted, &json!([])) }));
    declare(app("shop", &[], &Tenant::resources(&json!({}))))?;
    backend.converge().await?;
    let shop = Tenant::recorded(&backend.state().await?, "shop")?;
    shop.write("first").await?;

    declare(app("store", &["app:shop"], &Tenant::resources(&json!({}))))?;
    backend.converge().await?;
    assert_eq!(shop.read().await?, [first(), first(), first()], "through the logins from before the app had its new name");

    let taken = json!({
        "db": { "postgres": { "aliases": ["app:store/database:db"] } },
        "cart": { "kv": { "aliases": ["app:store/kv:cart"] } },
        "files": { "bucket": { "aliases": ["app:store/bucket:files"] } },
    });
    declare(app("api", &[], &taken))?;
    backend.converge().await?;
    let api = Tenant::recorded(&backend.state().await?, "shop")?;
    let read = [api.read().await?, shop.read().await?];
    assert_eq!(read, [[first(), first(), first()], [Answer::Refused, Answer::Refused, Answer::Refused]], "through the logins of the new owner, then through those of the former one");
    Ok(())
}

#[tokio::test]
async fn data_adopted_beside_its_former_app_answers_no_login_that_app_had_as_its_owner() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "adoption")?;
    let bound = |name: &str, origin: &str| json!({ "app": format!("app:{name}"), "resources": { "db": { origin: "shop_db" }, "files": { origin: "shop-files" } } });
    let declare = |others: &[Value], overrides: Value| {
        let apps = others.iter().cloned().chain([app("shop", &[], &Tenant::resources(&json!({})))]).collect::<Vec<_>>();
        backend.define(&json!({ "apps": apps, "local": local(&json!([]), &overrides) }))
    };
    declare(&[], json!([]))?;
    backend.converge().await?;
    let before = backend.state().await?;
    let owner = Tenant::recorded(&before, "shop")?;
    owner.write("first").await?;
    let server = database_server(&before)?;
    let (port, (reader, password)) = (recorded_port(server, PORT)?, server.login("shop_db_read").ok_or("the database has no reader")?);
    let reading = async || sqlstate(login(port, reader, password, "shop_db").await);
    assert_eq!(reading().await?, None, "the owner has a login that only reads");

    declare(&[], json!([bound("shop", "existing")]))?;
    backend.converge().await?;
    let api = app("api", &[], &json!({ "db": { "postgres": {} }, "files": { "bucket": {} } }));
    declare(&[api], json!([bound("api", "adopt"), bound("shop", "existing")]))?;
    backend.converge().await?;
    let after = backend.state().await?;
    let (adopted, borrowed) = (Tenant::recorded(&after, "shop")?, owner.borrowed(&after)?);
    assert_eq!(borrowed.read().await?, [first(), first(), first()], "through the logins the former owner has now");
    assert_eq!(
        (owner.read().await?, reading().await?.as_deref()),
        ([Answer::Refused, first(), Answer::Refused], Some("28P01")),
        "through those it had as the owner, of which only the one to its own key-value store is left"
    );
    borrowed.write("second").await?;
    let [row, _, object] = adopted.read().await?;
    assert_eq!([row, object], [(); 2].map(|()| Answer::Holds("second".to_owned())), "the new owner reads what its neighbor changed");
    Ok(())
}
