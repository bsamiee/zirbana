use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeSet;

use async_trait::async_trait;
use http::StatusCode;
use rcgen::generate_simple_self_signed;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use sqlx::AssertSqlSafe;
use zirbana::hosting;
use zirbana::literal;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, google_key, online, reply};
use zirbana_declarations::{ResourceKind, backend, environment, google, instance};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::rotation::Requested;
use zirbana_deployment::state::record::Engine;
use zirbana_deployment::state::work::rotation::Phase;
use zirbana_docker_tests::docker;
use zirbana_postgres::docker::{Configuration, ServerTls};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres_tests::{OwnServer, image, login, sqlstate};

use crate::accounts::serving;
use crate::environments::{Checkout, OWNER, runtime};
use crate::rotation::{finish, recorded_server, rotate};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct CloudSql {
    name: String,
    address: String,
    is_refusing: AtomicBool,
}

#[async_trait]
impl Cloud for CloudSql {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let path = request.uri().path().rsplit('/').collect::<Vec<_>>();
        match path.as_slice() {
            _ if self.is_refusing.swap(false, Ordering::Relaxed) => reply(StatusCode::FORBIDDEN, json!({ "error": { "code": 403, "status": "PERMISSION_DENIED" } }).to_string()),
            [name, "instances", ..] if *name == self.name => {
                let access = json!({ "ipv4Enabled": true, "authorizedNetworks": [{ "value": "0.0.0.0/0" }] });
                let instance = json!({
                    "name": name, "databaseVersion": "POSTGRES_18", "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "region": "europe-west1",
                    "ipAddresses": [{ "type": "PRIMARY", "ipAddress": self.address }], "settings": { "tier": "db-custom-2-7680", "ipConfiguration": access }
                });
                reply(StatusCode::OK, instance.to_string())
            }
            ["connectSettings", name, "instances", ..] if *name == self.name => reply(StatusCode::OK, "{}"),
            _ => reply(StatusCode::NOT_FOUND, "{}"),
        }
    }

    fn is_near(&self) -> bool { false }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn encrypted_server() -> Result<OwnServer, Box<dyn Error>> {
    let issued = generate_simple_self_signed(["postgres".to_owned()])?;
    let tls = ServerTls { chain: issued.cert.pem(), key: issued.signing_key.serialize_pem().into(), plaintext: ["0.0.0.0/0".parse()?].into() };
    OwnServer::of(Configuration { image: image("postgres")?, memory: const { NonZero::new(1 << 30) }, tls: Some(tls), .. }).await
}

async fn recorded_password(checkout: &Checkout) -> Outcome<SecretString> {
    let (state, server) = (checkout.state().await?, literal!(Name, "main"));
    let password = state.valid_logins(&server)?.administrator.password.clone();
    Ok(password)
}

async fn answers(port: NonZero<u16>, passwords: [&SecretString; 2]) -> Outcome<[Option<String>; 2]> {
    let [first, second] = passwords;
    Ok([sqlstate(login(port, ADMINISTRATOR, first, ADMINISTRATOR).await)?, sqlstate(login(port, ADMINISTRATOR, second, ADMINISTRATOR).await)?])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::before_the_server_took_the_next_password(true, "SELECT 1", [None, Some("28P01")])]
#[case::once_the_server_had_taken_it(false, "BEGIN; SELECT 1", [Some("28P01"), None])]
fn a_rotation_cut_at_the_administrator_of_a_hosted_server_goes_on_to_its_end_alone(#[case] is_refusing: bool, #[case] session: &str, #[case] cut: [Option<&str>; 2]) -> Outcome {
    const ENDED: [Option<&str>; 2] = [Some("28P01"), None];
    const PROJECT: &str = "shop";
    let own = runtime()?.block_on(encrypted_server())?;
    let address = docker(&["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &own.container()], "")?;
    let (port, name) = (own.ports[0], format!("db-{}", OWNER.simple()));
    let supplier = CloudSql { name: name.clone(), address, is_refusing: is_refusing.into() };
    let rotating = async || -> Outcome {
        let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
        let recorded = recorded_server("main", hosting::ResourceKind::Postgres, Engine::Postgres(None), None)?;
        checkout.update(|state| state.services.instances.insert(literal!(Name, "main").into(), recorded)).await?;
        let hosted = instance(ResourceKind::Postgres, "main").major(18).hosted(google::cloud_sql(PROJECT, "europe-west1", "db-custom-2-7680"));
        checkout.place("instance:main/runtime", serving(hosted, PROJECT, &name)?).await?;
        let former = recorded_password(&checkout).await?;
        own.execute(ADMINISTRATOR, &[&format!("ALTER ROLE {ADMINISTRATOR} PASSWORD '{}'", former.expose_secret())]).await?;
        let administrator = || Ok::<_, Box<dyn Error>>(Requested { addresses: BTreeSet::from(["instance:main/runtime".parse()?]), ..Requested::default() });

        let mut working = login(port, ADMINISTRATOR, &former, ADMINISTRATOR).await?;
        sqlx::raw_sql(AssertSqlSafe(session.to_owned())).execute(&mut working).await?;
        let (open, failure) = rotate(&checkout, administrator()?).await?;
        let next = recorded_password(&checkout).await?;
        let accepted = answers(port, [&former, &next]).await?;
        assert_eq!((open.phase, failure.is_some(), accepted.each_ref().map(Option::as_deref)), (Phase::Retiring, true, cut), "{failure:?}");
        let withdrawn = rotate(&checkout, Requested { withdraw: true, ..Requested::default() }).await;
        assert_matches!(&withdrawn, Err(DeploymentError::Destination { .. }), "the server may know either password by now: {withdrawn:?}");
        drop(working);

        let finished = finish(&checkout, Requested::default()).await?;
        let accepted = answers(port, [&former, &next]).await?;
        assert_eq!((finished.id, finished.phase, accepted.each_ref().map(Option::as_deref)), (open.id, Phase::Complete, ENDED));
        let following = finish(&checkout, administrator()?).await?;
        let accepted = answers(port, [&next, &recorded_password(&checkout).await?]).await?;
        assert_eq!((following.id == finished.id, accepted.each_ref().map(Option::as_deref)), (false, ENDED), "the next rotation draws a password of its own");
        Ok(())
    };
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(google_key(PROJECT)?), || online(supplier, async |_| rotating().await))
}
