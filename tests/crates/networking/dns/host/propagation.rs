use core::{assert_matches, time::Duration};
use std::{env, path::Path, process::Stdio};

use itertools::Itertools;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;
use zirbana_accounts::Provider;
use zirbana_accounts_tests::Outcome;
use zirbana_dns::changes::Capabilities;
use zirbana_dns::propagation::{Expectation, Propagation, propagation, resolver};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Visibility, Zone};
use zirbana_dns::{DnsError, Publication, ZoneClient};
use zirbana_docker_tests::{docker, image, unique_name};

// --- [VALUES] --------------------------------------------------------------------------

const NAME_SERVER_DIRECTORY: &str = "NAME_SERVERS";
const ENTER_NAMESPACE: &str = r#"mount --bind "$NAME_SERVERS/resolv.conf" /etc/resolv.conf && ip link set lo up && exec "$0" --exact "$1" --nocapture"#;
const WITHIN: Duration = Duration::from_secs(30);

const COREDNS_CONFIG: &str = "
test {
    bind 127.0.0.1 127.0.0.2
    file parent
}
live.test {
    bind 127.0.0.1 127.0.0.3
    file live {
        reload 3s
    }
}
whole.test deaf.test split.test {
    bind 127.0.0.3
    file held
}
lame.test {
    bind 127.0.0.3
    header {
        response clear aa
    }
    file lame
}
split.test {
    bind 127.0.0.4
    file empty
}
live.test deaf.test mute.test {
    bind 127.0.0.4
    acl {
        drop
    }
}
";

const PARENT_ZONE_RECORDS: &str = "
ns       A  127.0.0.2
held.ns  A  127.0.0.3
cdn      A  104.16.0.1
cdn      A  104.16.0.2
other.ns A  127.0.0.4
whole    NS held.ns
deaf     NS ns.deaf
ns.deaf  A  127.0.0.3
ns.deaf  A  127.0.0.4
split    NS held.ns
split    NS other.ns
lame     NS held.ns
mute     NS other.ns
lost     NS nowhere
live     NS ns.live
ns.live  A  127.0.0.3
ns.live  A  127.0.0.4
";

const AUTHORITATIVE_RECORDS: &str = "
www          A     203.0.113.9
late    3600 A     203.0.113.9
alias   3600 CNAME www.example.net.
edge         A     104.16.0.1
*.any        A     203.0.113.7
own.any      A     203.0.113.9
";

const ANSWERS: [(&str, &str, Option<u32>, &[&str], [bool; 2]); 15] = [
    ("www", "A", Some(300), &["203.0.113.9"], [true, false]),
    ("www", "A", Some(300), &["203.0.113.7"], [false, true]),
    ("www", "A", Some(300), &["203.0.113.7", "203.0.113.9"], [false, false]),
    ("www", "TXT", Some(300), &["\"proof\""], [false, true]),
    ("none", "A", Some(300), &["203.0.113.9"], [false, true]),
    ("old.any", "A", Some(300), &["203.0.113.7"], [true, true]),
    ("own.any", "A", Some(300), &["203.0.113.9"], [true, false]),
    ("late", "A", Some(300), &["203.0.113.9"], [false, false]),
    ("alias", "CNAME", Some(300), &["www.example.net."], [false, false]),
    ("edge", "CNAME", Some(60), &["cdn.test."], [true, false]),
    ("edge", "CNAME", Some(60), &["held.ns.test."], [false, false]),
    ("edge", "CNAME", Some(60), &["none.test."], [false, false]),
    ("sub", "NS", Some(300), &["ns.example.net."], [true, false]),
    ("edge", "A", None, &["203.0.113.7"], [true, false]),
    ("www", "A", None, &["203.0.113.9"], [false, false]),
];

const DELEGATIONS: [(&str, bool, fn([bool; 2]) -> [bool; 2]); 7] = [
    ("whole", true, |held| held),
    ("deaf", true, |held| held),
    ("split", true, |[_, is_withdrawn]| [false, is_withdrawn]),
    ("lame", true, |_| [false, false]),
    ("mute", false, |_| [false, false]),
    ("lost", false, |_| [false, false]),
    ("gone", false, |_| [false, true]),
];

// --- [FIXTURES] ------------------------------------------------------------------------

fn zone_file(server: &str, serial: u32, records: &str) -> String { format!("$TTL 300\n@ SOA {server} hostmaster {serial} 3600 600 86400 60\n@ NS {server}\n{records}\n") }

async fn with_name_servers(case: &str, run: impl AsyncFnOnce(&Path) -> Outcome) -> Outcome {
    if let Some(home) = env::var_os(NAME_SERVER_DIRECTORY) {
        let home = Path::new(&home);
        let mut server = Command::new(home.join("coredns")).current_dir(home).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let mut lines = BufReader::new(server.stdout.take().ok_or("the name servers opened no output")?).lines();
        while !lines.next_line().await?.ok_or("the name servers ended before they served")?.starts_with("CoreDNS-") {}
        return run(home).await;
    }
    let (home, name) = (TempDir::new()?, unique_name("zirbana-name-servers")?);
    docker(&["create", "--name", &name, &image("coredns")?], "")?;
    docker(&["cp", &format!("{name}:/coredns"), &home.path().display().to_string()], "")?;
    let files = [
        ("Corefile", COREDNS_CONFIG.to_owned()),
        ("resolv.conf", "nameserver 127.0.0.1\noptions timeout:2\n".to_owned()),
        ("parent", zone_file("ns.test.", 1, PARENT_ZONE_RECORDS)),
        ("held", zone_file("held.ns.test.", 1, &format!("{AUTHORITATIVE_RECORDS}sub 3600 NS ns.example.net."))),
        ("lame", zone_file("held.ns.test.", 1, AUTHORITATIVE_RECORDS)),
        ("empty", zone_file("other.ns.test.", 1, "")),
        ("live", zone_file("held.ns.test.", 1, "www A 203.0.113.7\nswitch A 203.0.113.9\nswitch AAAA 2001:db8::1")),
    ];
    files.iter().try_for_each(|(file, text)| fs_err::write(home.path().join(file), text))?;
    let mut entered = Command::new("unshare");
    entered.args(["--user", "--map-root-user", "--net", "--mount", "sh", "-c", ENTER_NAMESPACE]).arg(env::current_exe()?).arg(case).env(NAME_SERVER_DIRECTORY, home.path());
    entered.status().await?.success().ok_or_else(|| format!("{case} failed among its name servers").into())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn the_answers_of_the_delegated_servers_alone_prove_a_set_published_or_withdrawn() -> Outcome {
    with_name_servers("propagation::the_answers_of_the_delegated_servers_alone_prove_a_set_published_or_withdrawn", async |_| {
        for (label, is_delegated, proven) in DELEGATIONS {
            let domain = format!("{label}.test");
            let sets = ANSWERS.map(|(name, kind, ttl, values, _)| {
                let set = RecordSet::parse(&format!("{name}.{domain}"), kind, ttl.map_or(Ttl::Automatic, Ttl::Seconds), values.iter().copied())?;
                if ttl.is_some() { Ok(set) } else { set.proxied() }
            });
            let sets = sets.into_iter().collect::<Result<Vec<_>, DnsError>>()?;
            let expected = sets.into_iter().flat_map(|set| [Expectation::Published(set.clone()), Expectation::Withdrawn(set)]).collect();
            let listed = ["held.ns.test".to_owned()].into();
            let zone = Zone { domain, provider: Some(Provider::Cloudflare), account: None, status: None, plan: None, visibility: Some(Visibility::Public), name_servers: listed };
            let seen = propagation(&resolver()?, &zone, Capabilities { flattens_cnames: true, ..Capabilities::default() }, expected).await?;
            let verdicts = seen.iter().map(Propagation::is_proven).collect::<Vec<_>>();
            let want = ANSWERS.map(|(.., held)| proven(held)).concat();
            assert_eq!((verdicts, zone.is_delegated().await?), (want, is_delegated), "published, withdrawn and delegated for\n{}", seen.iter().format("\n"));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_direct_route_cannot_retire_the_proxy_while_one_address_family_still_uses_it() -> Outcome {
    with_name_servers("propagation::a_direct_route_cannot_retire_the_proxy_while_one_address_family_still_uses_it", async |_| {
        let client = ZoneClient::external("live.test").await?;
        let switch = |name: &str, kind: &str, address: &str| {
            let tunnel = RecordSet::parse(name, "CNAME", Ttl::Automatic, ["origin.example.net."])?.proxied()?;
            let direct = RecordSet::parse(name, kind, Ttl::Seconds(300), [address])?;
            Ok::<_, DnsError>(Publication::new(client.zone().clone(), Uuid::nil(), vec![tunnel]).next(vec![direct]))
        };
        let ipv4 = switch("switch.live.test", "A", "203.0.113.9")?;
        let ipv6 = switch("switch.live.test", "AAAA", "2001:db8::1")?;
        let proxied = ipv4.desired().iter().chain(ipv6.desired()).cloned().map(RecordSet::proxied).collect::<Result<_, _>>()?;
        let dual = Publication::new(ipv4.zone.clone(), ipv4.owner, proxied).next(ipv4.desired().to_vec());
        let pending = async |direct: &Publication| -> Outcome<Vec<Expectation>> {
            match client.probe(direct).await {
                Err(DnsError::Unconfirmed { unproven, .. }) => Ok(unproven.into_iter().map(|seen| seen.expected).collect()),
                outcome => Err(format!("one family is still proxied, got {outcome:?}").into()),
            }
        };
        let missing = |other: &Publication| other.desired().iter().map(|set| Expectation::Absent(set.key().clone())).collect::<Vec<_>>();
        assert_eq!(
            [pending(&ipv4).await?, pending(&ipv6).await?, pending(&dual).await?],
            [missing(&ipv6), missing(&ipv4), missing(&ipv6)],
            "each stale address family should be reported once, whether the proxy held a CNAME or both address sets"
        );
        client.confirm(&switch("www.live.test", "A", "203.0.113.7")?, &[], WITHIN).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_change_settles_once_the_address_that_answers_serves_it() -> Outcome {
    with_name_servers("propagation::a_change_settles_once_the_address_that_answers_serves_it", async |home| {
        let client = ZoneClient::external("live.test").await?;
        let direct = |address: &str| Ok::<_, DnsError>(vec![RecordSet::parse("www.live.test", "A", Ttl::Seconds(300), [address])?]);
        let proxied = vec![RecordSet::parse("www.live.test", "CNAME", Ttl::Automatic, ["origin.example.net."])?.proxied()?];
        let changes = [(2, direct("203.0.113.7")?, direct("203.0.113.9")?, Some("203.0.113.9")), (3, direct("203.0.113.9")?, proxied.clone(), Some("104.16.0.1")), (4, proxied, Vec::new(), None)];
        for (serial, previous, desired, served) in changes {
            let publication = Publication::new(client.zone().clone(), Uuid::nil(), previous).next(desired);
            let early = client.probe(&publication).await;
            assert_matches!(early, Err(DnsError::Unconfirmed { .. }), "{:?} is still served beside a silent address", publication.previous());
            let records = served.map_or_default(|address| format!("www A {address}"));
            fs_err::write(home.join("live"), zone_file("held.ns.test.", serial, &records))?;
            client.settle(&client.plan(&publication, false).await?, WITHIN).await?;
        }
        Ok(())
    })
    .await
}
