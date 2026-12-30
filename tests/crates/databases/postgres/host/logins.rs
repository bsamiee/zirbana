use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgConnection};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::roles::{ClientLogin, Login, ValidLogins};
use zirbana_postgres_tests::{OwnServer, image, login, sqlstate};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn execute(own: &OwnServer, statements: &[&str]) -> Result<(), sqlx::Error> {
    let mut session = own.login(own.ports[0], ADMINISTRATOR, ADMINISTRATOR).await?;
    for statement in statements {
        sqlx::raw_sql(AssertSqlSafe((*statement).to_owned())).execute(&mut session).await?;
    }
    Ok(())
}

async fn acts_as(session: &mut PgConnection, principal: &str) -> Result<(String, bool, bool), sqlx::Error> {
    sqlx::query_as("SELECT current_user::text, pg_has_role($1, 'USAGE'), pg_has_role($1, 'SET')").bind(principal).fetch_one(session).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_promoted_server_ends_with_the_valid_logins_and_leaves_those_somebody_made_by_hand() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let (server, port) = (own.server(), own.ports[0]);
    execute(&own, &["CREATE DATABASE shop", "CREATE ROLE writer", "CREATE ROLE reader", "CREATE ROLE visitor LOGIN PASSWORD 'visitor'"]).await?;
    let [first, second] = ["first", "second"].map(SecretString::from);
    let of = |user, password| Login { user, password };
    let client = |user, password, principal: &str| ClientLogin { login: of(user, password), principal: principal.to_owned().into(), acts_as_principal: principal == "writer" };
    let before = ValidLogins {
        administrator: of(ADMINISTRATOR, &own.password),
        roles: vec![of("writer", &first), of("reader", &first), of("archivist", &first)],
        clients: vec![client("app", &first, "writer"), client("guest", &first, "viewer")],
        replication: vec![of("follower", &first)],
        ..
    };
    let incomplete = server.restore_logins(&before).await.map_err(|failure| failure.to_string());
    assert!(incomplete.as_ref().is_err_and(|failure| ["viewer", "guest", "archivist"].iter().all(|lost| failure.contains(lost))), "{incomplete:?} without two roles that were lost");
    let mut former = login(port, "writer", &first, "shop").await?;
    let mut app = login(port, "app", &first, "shop").await?;
    assert_eq!(acts_as(&mut app, "writer").await?, ("writer".to_owned(), true, true), "a login of the same app, although another client was withheld");

    execute(&own, &["CREATE ROLE viewer"]).await?;
    let after = ValidLogins {
        administrator: of("operator", &second),
        roles: vec![of("writer", &second)],
        clients: vec![client("guest", &first, "viewer")],
        replication: vec![of("follower", &first), of("follower_next", &second)],
        router: vec![of("router", &second)],
        ..
    };
    let ended = server.restore_logins(&after).await?;
    assert_eq!(ended, ["app", "reader"].map(str::to_owned).into(), "logins of nobody any more");
    for (session, whose) in [(&mut app, "a login that ended"), (&mut former, "a password before the present one")] {
        assert!(sqlx::raw_sql("SELECT").execute(session).await.is_err(), "a session of {whose}");
    }
    let mut guest = login(port, "guest", &first, "shop").await?;
    assert_eq!(acts_as(&mut guest, "viewer").await?, ("guest".to_owned(), true, false), "a client of another program");
    let refused = async |user: &str, password: &SecretString| Ok::<_, sqlx::Error>(sqlstate(login(port, user, password, "shop").await)?.is_some());
    let valid = [("writer", &second), ("follower", &first), ("follower_next", &second), ("router", &second), ("operator", &second), ("visitor", &"visitor".into())];
    for (user, password) in valid {
        assert!(!refused(user, password).await?, "`{user}` is refused");
    }
    for (user, password) in [("writer", &first), ("reader", &first), ("app", &first), (ADMINISTRATOR, &own.password)] {
        assert!(refused(user, password).await?, "`{user}` still signs in");
    }
    assert_eq!(server.restore_logins(&after).await?, BTreeSet::new(), "a repeat");
    Ok(())
}
