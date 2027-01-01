use core::{error::Error, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::SecretString;
use url::{Host, ParseError};
use zirbana_postgres::connection::{Access, Connection, Transport, Trust};
use zirbana_postgres::docker::{MemberAddress, Router};
use zirbana_postgres::pgbouncer::{Route, Routes, Traffic};
use zirbana_postgres::replication::{Activity, Address, Routing};

use super::replication::{instant, names, readings, timeline};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn led(routes: &Routes, database: &str) -> Option<[(u16, Traffic); 2]> {
    let [session, transaction, reading] = Access::ALL.map(|access| routes.names.get(&access.name(database)));
    let route = |route: &Route| (route.port.get(), route.traffic);
    Some([route(session.filter(|_| session == transaction)?), route(reading?)])
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn member(port: u16) -> Result<MemberAddress, Box<dyn Error>> { Ok(MemberAddress { address: Address { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port: NonZero::try_from(port)?, .. }, .. }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::public_roots(Trust::Public, "db.example", "sslmode=verify-full&sslrootcert=system")]
#[case::authority_of_many(Trust::Authority(String::new()), "[2001:db8::5]", "sslmode=verify-full&sslrootcert=/run/root%20%26%20co.pem")]
#[case::authority_of_the_server_alone(Trust::Server(String::new()), "203.0.113.5", "sslmode=verify-ca&sslrootcert=/run/root%20%26%20co.pem")]
#[case::no_verification(Trust::Unverified, "db.example", "sslmode=require")]
fn a_url_says_how_a_client_checks_the_server(#[case] trust: Trust, #[case] host: &str, #[case] parameters: &str) -> Result<(), ParseError> {
    let (host, password) = (Host::parse(host)?, SecretString::from("50%+/@"));
    let connection = Connection { host: &host, port: const { NonZero::new(5433).unwrap() }, tls: &Transport::Tls(trust), user: "sales%20eu", password: &password, .. };
    assert_eq!(connection.url("/run/root & co.pem")?.as_str(), format!("postgresql://sales%2520eu:50%25%2B%2F%40@{host}:5433/postgres?{parameters}"));
    Ok(())
}

#[test]
fn requests_wait_while_nobody_writes_and_never_go_back_to_a_former_writer() -> Result<(), Box<dyn Error>> {
    use Activity::{Following, Leaving, Writing};
    use Traffic::{Draining, Open, Paused};

    const MAX_STALENESS: Duration = Duration::from_secs(10);
    let [main, second, third] = names(["main", "second", "third"])?;
    let members = BTreeMap::from([(main.clone(), member(1)?), (second.clone(), member(2)?), (third.clone(), member(3)?)]);
    let databases = BTreeMap::from([("shop".to_owned(), Some(MAX_STALENESS)), ("blog".to_owned(), None)]);
    let router = Router { timeline: timeline(1), members, databases, user: "router".to_owned(), password: SecretString::from("drawn"), tls: Transport::Plain };

    let turns = [
        (1, vec![(&main, 1, 100, Writing), (&second, 1, 100, Following)], [(1, Open), (2, Open)], "both answer"),
        (2, vec![(&second, 1, 100, Following)], [(1, Paused), (2, Open)], "the writer is silent, and the standby is young enough"),
        (13, vec![(&second, 1, 100, Following)], [(1, Paused), (1, Paused)], "nobody has heard the writer for longer than readers accept"),
        (13, vec![(&second, 2, 105, Leaving), (&third, 2, 105, Following)], [(2, Draining), (2, Draining)], "the promoted one gets its logins, and a standby can lack them"),
        (14, vec![(&second, 2, 110, Writing), (&third, 2, 105, Following)], [(2, Open), (2, Open)], "the standby is promoted"),
        (15, vec![(&main, 1, 900, Writing), (&second, 2, 120, Writing)], [(2, Open), (2, Open)], "the former writer comes back with more WAL"),
        (16, vec![(&main, 1, 900, Writing)], [(2, Paused), (2, Paused)], "the former writer answers alone"),
        (17, vec![(&main, 2, 130, Following), (&second, 2, 130, Writing)], [(2, Open), (1, Open)], "the former writer follows"),
        (18, vec![(&main, 2, 130, Following), (&second, 2, 130, Leaving)], [(2, Draining), (1, Open)], "a switchover begins"),
        (19, vec![(&main, 2, 130, Writing), (&second, 2, 131, Writing), (&third, 2, 131, Following)], [(2, Paused), (2, Paused)], "two write on one timeline, and a standby follows either"),
        (20, vec![(&second, 2, 140, Writing), (&third, 3, 140, Following)], [(2, Paused), (2, Paused)], "a standby follows a writer that the router cannot reach"),
    ];
    let (mut routing, mut routes) = (Routing::new(router.timeline, MAX_STALENESS), Routes::default());
    for (elapsed, answers, expected @ [writer, _], when) in turns {
        routing = routing.observe(readings(&answers, elapsed));
        routes = router.routes(&routing, &routes, instant(elapsed));
        assert_eq!([led(&routes, "shop"), led(&routes, "blog")], [Some(expected), Some([writer; 2])], "{when}, for readers with and without a limit on staleness");
    }

    assert_eq!(routes.timeline, Some(timeline(3)), "what a restarted router goes on from");
    let restarted = Routing::new(timeline(3), MAX_STALENESS).observe(readings(&[(&second, 2, 950, Writing)], 21));
    let routes = router.routes(&restarted, &Routes::default(), instant(21));
    assert_eq!(led(&routes, "shop").map(|routes| routes.map(|(_, traffic)| traffic)), Some([Paused; 2]), "a restarted router meets a former writer alone");

    let alone = Router { members: BTreeMap::from([(main.clone(), member(1)?)]), ..router };
    for (answers, expected) in [(vec![(&main, 3, 960, Leaving)], Draining), (vec![], Paused), (vec![(&main, 3, 970, Writing)], Open)] {
        routing = routing.observe(readings(&answers, 22));
        assert_eq!(led(&alone.routes(&routing, &Routes::default(), instant(22)), "shop"), Some([(1, expected); 2]), "a server without standbys that restarts");
    }
    Ok(())
}
