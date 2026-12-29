use core::error::Error;

use serde_json::json;

use crate::support::machine::{Machine, answering, app, unrouted, with};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_whose_schema_is_refused_holds_back_nothing_of_its_neighbor_on_the_same_server() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("neighbor").await?;
    let blog = app("blog", &json!({ "db": { "postgres": { "structure": "./sql" } } }), &json!({ "serve": unrouted("blog") }));
    let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": answering("web") }));
    let shared = json!([{ "service": "postgres", "id": "instance:shared", "serves": ["app:web", "app:blog"] }]);
    machine.define(&json!([blog, web]), &with(machine.routed("app:web/process:serve"), &json!({ "instances": shared })))?;
    let schema = machine.author.path().join("sql");
    fs_err::create_dir(&schema)?;
    let neighbor = async || -> Result<_, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(name, _)| name.starts_with("app.web.")).collect::<Vec<_>>()) };

    fs_err::write(schema.join("posts.sql"), "create table posts (id missing_type);")?;
    let refused = machine.apply().await?;
    assert!(refused.failures.iter().any(|failure| failure.contains("app:blog/database:db")), "{refused:?}");
    assert_eq!((refused.released, machine.served("example.org").await?.as_str()), (["web".to_owned()].into(), "web"));
    let released = neighbor().await?;

    fs_err::write(schema.join("posts.sql"), "create table posts (id int);")?;
    machine.converge().await?;
    assert_eq!(neighbor().await?, released, "the repair of one app replaces nothing of the other");
    Ok(())
}
