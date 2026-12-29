use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_deployment::host::ownership::project;
use zirbana_docker::{Docker, Project, networks};
use zirbana_docker_tests::docker;

use crate::support::machine::{Machine, WITHIN, app, internet, unrouted, with};
use crate::support::{Report, own_project, running, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "app:studio/database:db";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consumer {
    Beside,
    Elsewhere,
}

struct Shop<'machine> {
    studio: &'machine Machine,
    machine: &'machine Machine,
    name: Name,
    project: Project,
}

impl<'machine> Shop<'machine> {
    fn new(studio: &'machine Machine, machine: &'machine Machine) -> Result<Self, Box<dyn Error>> {
        let name = Name::try_new(unique("shop"))?;
        let project = project(&name, &literal!(Name, "production"));
        own_project(&studio.docker, &project.name)?;
        Ok(Self { studio, machine, name, project })
    }

    fn environment(&self) -> String { format!("{}/production", self.name) }

    fn define(&self, revision: Option<&str>, networks: &Value) -> Result<(), Box<dyn Error>> {
        let field = |field: &str| json!({ "output": { "from": "app:shop/database:orders", "field": field } });
        let connecting = json!({
            "env": { "DB_HOST": field("host"), "DB_PORT": field("port"), "DB_URL": field("url") },
            "entry": ["sh", "-c", r#"nc -z -w 5 "$DB_HOST" "$DB_PORT" && mkdir -p /www && exec httpd -f -p 8080 -h /www"#]
        });
        let consumer = app("shop", &json!({ "orders": { "postgres": {} } }), &json!({ "serve": with(unrouted("shop"), &connecting) }));
        let imported = revision.map(|revision| format!("{}/production/{DATABASE}@{revision}", self.studio.backend));
        let overrides = imported.iter().map(|granted| json!({ "app": "app:shop", "resources": { "orders": { "granted": granted } } })).collect::<Vec<_>>();
        let apps = imported.iter().map(|_| &consumer).collect::<Vec<_>>();
        let production = json!({ "id": "environment:production", "machines": [self.machine.named("machine:web")], "networks": networks, "overrides": overrides });
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.name, "apps": apps, "environments": [production] });
        Ok(fs_err::write(self.studio.runner.path().join("backend.ts"), format!("export default {document};\n"))?)
    }

    fn engine(&self, arguments: &[&str]) -> Command {
        let mut command = self.studio.elsewhere(arguments);
        command.envs(internet()).env("ZIRBANA_MACHINE_WEB_KEY", &self.machine.key);
        command
    }

    async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&timeout(WITHIN, self.engine(&["apply", "--json", "production"]).output()).await??) }

    async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.studio.docker, &self.project).await }

    async fn program(&self) -> Result<String, Box<dyn Error>> {
        let programs = self.running().await?;
        Ok(programs.get("app.shop.serve.1").cloned().ok_or_else(|| format!("the consumer does not run: {programs:?}"))?)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn office(producer: &Machine, consumer: &Machine) -> Result<Value, Box<dyn Error>> {
    let [first, second, third, fourth] = producer.private.parse::<Ipv4Addr>()?.octets();
    let beside = Ipv4Addr::new(first, second, third, fourth ^ 1).to_string();
    consumer.exec(&["ip", "address", "add", &beside, "dev", "lo", "valid_lft", "1800", "preferred_lft", "1800", "noprefixroute"])?;
    let range = format!("{}/31", Ipv4Addr::new(first, second, third, fourth & !1));
    Ok(json!([{ "id": "network:office", "blocks": [range], "subnets": [{ "cidr": range, "machines": ["machine:web"] }] }]))
}

fn revision(offers: &Value) -> Result<&str, Box<dyn Error>> {
    let offers = offers.pointer("/grants").and_then(|grants| grants.get(DATABASE)?.get("offers")?.as_object()).ok_or("the producer recorded no offer")?;
    Ok(offers.keys().exactly_one().map_err(|offers| format!("one revision was expected: {}", offers.count()))?)
}

async fn variable(docker: &Docker, id: &str, name: &str) -> Result<String, Box<dyn Error>> {
    let variables = docker.container(id).await?.and_then(|container| container.config?.env).ok_or("the program has no variables")?;
    Ok(variables.iter().find_map(|variable| variable.strip_prefix(name)?.strip_prefix('=')).ok_or_else(|| format!("the program got no {name}"))?.to_owned())
}

async fn query(studio: &Machine, url: &str, statement: &str) -> Result<String, Box<dyn Error>> {
    let servers = studio.running().await?;
    let server = servers.iter().filter(|(name, _)| !name.starts_with("app.") && !name.ends_with("-pgbouncer")).map(|(_, id)| id).exactly_one();
    let server = server.map_err(|servers| format!("one database server was expected: {}", servers.count()))?;
    Ok(docker(&["exec", server, "psql", url, "-X", "-At", "--set=ON_ERROR_STOP=1", "-c", statement], "")?.trim().to_owned())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::on_the_machine_of_the_database(Consumer::Beside)]
#[case::on_another_machine_of_a_private_network(Consumer::Elsewhere)]
#[tokio::test]
async fn an_app_signs_in_to_the_database_another_backend_granted(#[case] consumer: Consumer) -> Result<(), Box<dyn Error>> {
    let studio = Machine::with_engine("grants").await?;
    let other = match consumer {
        Consumer::Beside => None,
        Consumer::Elsewhere => Some(Machine::with_engine("consumer").await?),
    };
    let networks = other.as_ref().map(|other| office(&studio, other)).transpose()?.unwrap_or_else(|| json!([]));
    let shop = Shop::new(&studio, other.as_ref().unwrap_or(&studio))?;
    let producer = app("studio", &json!({ "db": { "postgres": {} } }), &json!({ "serve": unrouted("studio") }));
    let grants = json!([{ "from": DATABASE, "to": [shop.environment()], "access": "write" }]);
    studio.define(&json!([producer]), &json!({ "grants": grants, "networks": networks }))?;
    studio.converge().await?;
    let before = studio.running().await?;
    shop.define(Some(revision(&serde_json::to_value(studio.state().await?)?)?), &networks)?;

    let waiting = shop.apply().await?;
    assert_eq!(shop.running().await?.len(), 0, "an app whose import nobody opened yet: {waiting:?}");
    studio.converge().await?;
    let opened = studio.running().await?;
    if consumer == Consumer::Beside {
        assert_eq!(opened, before, "opening a path on the same machine restarts nothing of the producer");
    }
    shop.apply().await?.whole()?;

    let program = shop.program().await?;
    let url = variable(&studio.docker, &program, "DB_URL").await?;
    assert_eq!(query(&studio, &url, "select 1").await?, "1", "the login of the grant");

    let private = studio.docker.container(opened.get("app.studio.serve.1").ok_or("the producer's app does not run")?).await?.ok_or("the producer's app disappeared")?;
    let private = networks::addresses(&private, &studio.project.network().name).next().ok_or("the producer's app has no network address")?;
    assert!(docker(&["exec", &program, "nc", "-z", "-w", "2", &private.to_string(), "8080"], "").is_err(), "a program without a grant answered another backend");
    Ok(())
}

#[tokio::test]
async fn a_granted_database_stays_until_its_consumer_lets_go() -> Result<(), Box<dyn Error>> {
    let studio = Machine::with_engine("grant-hold").await?;
    let shop = Shop::new(&studio, &studio)?;
    let producer = app("studio", &json!({ "db": { "postgres": {} } }), &json!({ "serve": unrouted("studio") }));
    let networks = json!([]);
    studio.define(&json!([producer]), &json!({ "grants": [{ "from": DATABASE, "to": [shop.environment()] }] }))?;
    studio.converge().await?;
    shop.define(Some(revision(&serde_json::to_value(studio.state().await?)?)?), &networks)?;
    drop(shop.apply().await?);
    studio.converge().await?;
    shop.apply().await?.whole()?;

    let owner = studio.running().await?.remove("app.studio.serve.1").ok_or("the producer's app does not run")?;
    let owner = variable(&studio.docker, &owner, "ZIRBANA_DB_URL").await?;
    query(&studio, &owner, "create table orders as select 'indigo' as word").await?;
    let consumer = variable(&studio.docker, &shop.program().await?, "DB_URL").await?;
    let read = async || {
        docker(&["exec", &shop.program().await?, "sh", "-c", r#"nc -z -w 5 "$DB_HOST" "$DB_PORT""#], "")?;
        query(&studio, &consumer, "select word from orders").await
    };
    assert_eq!(read().await?, "indigo", "a table the producer made after the grant");
    assert!(query(&studio, &consumer, "insert into orders values ('ochre')").await.is_err(), "a grant to read wrote a row");

    studio.define(&json!([]), &json!({}))?;
    studio.converge().await?;
    assert_eq!(read().await?, "indigo", "the database after the producer dropped its app and the grant");
    let delete = async || studio.engine(&["destroy", "production", "--delete", DATABASE, "--apply"]).output().await;
    let refused = delete().await?;
    let reason = [&refused.stdout, &refused.stderr].map(|text| String::from_utf8_lossy(text)).concat();
    assert!(!refused.status.success() && reason.contains(&shop.environment()), "the producer deleted a database another backend uses: {refused:?}");
    assert_eq!(read().await?, "indigo", "the database after its removal was refused");
    shop.apply().await?.whole()?;
    assert_eq!(read().await?, "indigo", "the database after another release of its consumer");

    shop.define(None, &networks)?;
    shop.apply().await?.whole()?;
    succeeded(delete().await?)?;
    let left = match studio.volumes().await?.len() {
        0 => None,
        _ => sqlx::query_scalar::<_, String>("SELECT datname::text FROM pg_database WHERE datname = 'studio_db'").fetch_optional(&mut studio.postgres("postgres").await?).await?,
    };
    assert_eq!(left, None, "the database outlived its deletion");
    Ok(())
}
