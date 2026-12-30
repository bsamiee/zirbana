use core::{error::Error, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::iproduct;
use proptest::collection::btree_set;
use proptest::{prelude::prop_assert_eq, property_test};
use secrecy::SecretString;
use url::Host;
use zirbana_postgres::connection::{Access, Tls};
use zirbana_postgres::docker::{MemberAddress, Router};
use zirbana_postgres::pgbouncer::{Routes, Timeline, Traffic};
use zirbana_postgres::replication::{Activity, Address, Routing};

use super::replication::{at, instant, names, readings};

// --- [VALUES] --------------------------------------------------------------------------

const MAX_STALENESS: Duration = Duration::from_secs(10);

// --- [FIXTURES] ------------------------------------------------------------------------

fn member(port: u16) -> Result<MemberAddress, Box<dyn Error>> { Ok(MemberAddress { address: Address { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port: NonZero::try_from(port)?, .. }, .. }) }

fn led(routes: &Routes, database: &str) -> Option<[(u16, Traffic); 2]> {
    let routes = routes.databases.get(database).filter(|routes| routes.session == routes.transaction)?;
    Some([&routes.session, &routes.reading].map(|route| (route.port.get(), route.traffic)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_name_in_a_pooler_belongs_to_one_database(#[strategy = btree_set("[a-z]{1,2}(_tx|_ro|-tx|_read)?", 1..12)] databases: BTreeSet<String>) {
    let names = iproduct!(&databases, Access::ALL).map(|(database, access)| (access.name(database), (database.clone(), access))).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(names.len(), 3 * databases.len(), "{:?}", names);
    for (name, (database, access)) in &names {
        prop_assert_eq!(Access::parse(name), (database.as_str(), *access));
    }
}

#[test]
fn requests_wait_while_nobody_writes_and_never_go_back_to_a_former_writer() -> Result<(), Box<dyn Error>> {
    use Activity::{Following, Leaving, Writing};
    use Traffic::{Draining, Open, Paused};

    let [main, second, third] = names(["main", "second", "third"])?;
    let members = BTreeMap::from([(main.clone(), member(1)?), (second.clone(), member(2)?), (third.clone(), member(3)?)]);
    let databases = BTreeMap::from([("shop".to_owned(), Some(MAX_STALENESS)), ("blog".to_owned(), None)]);
    let settings = Router { system: at(0, 0).system, timeline: 1, members, databases, user: "router".to_owned(), password: SecretString::from("drawn"), tls: Tls::Disabled };
    let router = serde_path_to_error::deserialize::<_, Router>(serde_json::to_value(&settings)?)?;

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
    ];
    let (mut routing, mut routes) = (Routing::new(router.system, router.timeline, MAX_STALENESS), Routes::default());
    for (elapsed, answers, expected, when) in turns {
        routing = routing.observe(readings(&answers, elapsed));
        routes = router.routes(&routing, &routes, instant(elapsed));
        let [writer, _] = expected;
        assert_eq!((led(&routes, "shop"), led(&routes, "blog")), (Some(expected), Some([writer; 2])), "{when}, for readers with and without a limit on staleness");
    }

    assert_eq!(routes.timeline, Some(Timeline { system: router.system, id: 2 }), "what a restarted router goes on from");
    let restarted = Routing::new(router.system, 2, MAX_STALENESS).observe(readings(&[(&main, 1, 950, Writing)], 20));
    let routes = router.routes(&restarted, &Routes::default(), instant(20));
    assert_eq!(led(&routes, "shop").map(|routes| routes.map(|(_, traffic)| traffic)), Some([Paused; 2]), "a restarted router meets the former writer alone");
    Ok(())
}
