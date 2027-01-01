use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use serde_json::{Value, json};
use zirbana_accounts::Operation;
use zirbana_accounts_tests::{Answers, Bytes, Internet, Outcome, Request, accounts, census, online};
use zirbana_dns::capabilities::Capacity;
use zirbana_dns::records::{RecordSet, RecordType, Ttl};
use zirbana_dns::zones::{Content, Zone};
use zirbana_dns::{DnsError, RecordChange, ZoneClient};

// --- [VALUES] --------------------------------------------------------------------------

const SERVERS: [&str; 2] = ["ns-1.awsdns-01.com", "ns-2.awsdns-02.net"];

// --- [FIXTURES] ------------------------------------------------------------------------

fn record_set(name: &str, kind: &str, parts: &str) -> String { format!("<ResourceRecordSet><Name>{name}</Name><Type>{kind}</Type>{parts}</ResourceRecordSet>") }

fn simple_set(name: &str, kind: &str, ttl: u32, value: &str) -> String {
    record_set(name, kind, &format!("<TTL>{ttl}</TTL><ResourceRecords><ResourceRecord><Value>{value}</Value></ResourceRecord></ResourceRecords>"))
}

fn answer(request: &Request<Bytes>) -> Option<Value> {
    const NAME: &str = r"my\040printer._ipp._tcp.example.com.";
    const TEXT: &str = r"gr\303\274n";
    let body = str::from_utf8(request.body()).ok()?;
    let zone = |id: &str| format!("<HostedZone><Id>/hostedzone/{id}</Id><Name>example.com.</Name><CallerReference>0f0f2c5e-6f0b-4d0c-9d3a-6c5a1c0e7a11</CallerReference></HostedZone>");
    let (operation, answered) = match (request.method().as_str(), request.uri().path().trim_start_matches("/2013-04-01/")) {
        ("GET", "hostedzone") => ("ListHostedZones", format!("<HostedZones>{}{}</HostedZones><IsTruncated>false</IsTruncated><MaxItems>100</MaxItems>", zone("HELD"), zone("GONE"))),
        ("GET", "hostedzone/HELD") => {
            let servers = SERVERS.map(|server| format!("<NameServer>{server}</NameServer>")).concat();
            ("GetHostedZone", format!("{}<DelegationSet><NameServers>{servers}</NameServers></DelegationSet>", zone("HELD")))
        }
        ("GET", "hostedzonelimit/HELD/MAX_RRSETS_BY_ZONE") => ("GetHostedZoneLimit", "<Limit><Type>MAX_RRSETS_BY_ZONE</Type><Value>10000</Value></Limit><Count>5</Count>".to_owned()),
        ("GET", "hostedzone/HELD/dnssec") => ("GetDNSSEC", "<Status><ServeSignature>SIGNING</ServeSignature></Status><KeySigningKeys></KeySigningKeys>".to_owned()),
        ("GET", "hostedzone/HELD/rrsetprotection") => {
            let protection = "<ResourceRecordSetProtection><RecordName>pay.example.com.</RecordName><RecordType>A</RecordType></ResourceRecordSetProtection>";
            ("ListResourceRecordSetProtections", format!("<ResourceRecordSetProtections>{protection}</ResourceRecordSetProtections>"))
        }
        ("POST", "tags/hostedzone") if !body.contains("GONE") => {
            let tags = "<ResourceTagSet><ResourceType>hostedzone</ResourceType><ResourceId>HELD</ResourceId><Tags></Tags></ResourceTagSet>";
            ("ListTagsForResources", format!("<ResourceTagSets>{tags}</ResourceTagSets>"))
        }
        ("POST", "/" | "") if body.contains("Action=GetCallerIdentity") => ("GetCallerIdentity", "<GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult>".to_owned()),
        ("GET", "hostedzone/HELD/rrset") => {
            let alias = "<AliasTarget><HostedZoneId>Z2FDTNDATAQYW2</HostedZoneId><DNSName>d111.cloudfront.net.</DNSName><EvaluateTargetHealth>false</EvaluateTargetHealth></AliasTarget>";
            let weighted = "<SetIdentifier>blue</SetIdentifier><Weight>0</Weight><TTL>60</TTL><ResourceRecords><ResourceRecord><Value>192.0.2.1</Value></ResourceRecord></ResourceRecords>";
            let sets = [
                simple_set("example.com.", "NS", 172_800, "ns-1.awsdns-01.com."),
                simple_set("example.com.", "SOA", 900, "ns-1.awsdns-01.com. awsdns-hostmaster.amazon.com. 1 7200 900 1209600 86400"),
                simple_set(NAME, "TXT", 300, &format!("\"{TEXT}\"")),
                record_set("shop.example.com.", "A", alias),
                record_set("www.example.com.", "A", weighted),
            ];
            ("ListResourceRecordSets", format!("<ResourceRecordSets>{}</ResourceRecordSets><IsTruncated>false</IsTruncated><MaxItems>300</MaxItems>", sets.concat()))
        }
        ("POST", "hostedzone/HELD/rrset") => {
            let is_rewritten = [NAME, TEXT].iter().all(|text| body.matches(text).count() == 2);
            let is_put_in_place = body.matches("<Action>UPSERT</Action>").count() == 1 && ["<Type>NS</Type>", "<TTL>300</TTL>", "ns-1.awsdns-01.com."].iter().all(|text| body.contains(text));
            let changed = "<ChangeInfo><Id>/change/C1</Id><Status>PENDING</Status><SubmittedAt>2026-12-24T00:00:00Z</SubmittedAt></ChangeInfo>";
            (is_rewritten || is_put_in_place).then(|| ("ChangeResourceRecordSets", changed.to_owned()))?
        }
        _ => return None,
    };
    Some(json!(format!("<{operation}Response>{answered}</{operation}Response>")))
}

fn printer() -> Result<RecordSet, DnsError> { RecordSet::parse(r"my\032printer._ipp._tcp.example.com", "TXT", Ttl::Seconds(300), ["\"grün\""]) }

async fn opened(internet: &Internet) -> Result<ZoneClient, DnsError> { ZoneClient::open(Arc::new(accounts::aws(internet, "us-east-1").await), "example.com", Some("HELD")).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_zone_made_by_hand_is_read_with_its_limits_and_with_what_only_route53_can_answer() -> Outcome {
    online(Answers(answer), async |internet| {
        let zones = census::<Zone>(&accounts::aws(internet, "us-east-1").await).await?;
        let listed = zones.into_iter().map(|zone| (zone.identity.id, zone.owner, zone.observed.name_servers)).collect_vec();
        assert_eq!(listed, [("HELD".to_owned(), None, BTreeSet::from(SERVERS.map(str::to_owned)))], "one that was deleted meanwhile ends no listing");

        let (zone, desired) = (opened(internet).await?, RecordSet::parse("pay.example.com", "A", Ttl::Seconds(300), ["192.0.2.1"])?);
        let Capacity { limit, used, protected, is_signed, .. } = zone.capacity().await?;
        assert_eq!((limit, used, protected, is_signed), (Some(10_000), Some(5), [desired.key().clone()].into(), true));
        let refused = zone.refusals(&[RecordChange { key: desired.key().clone(), previous: Vec::new(), desired: Some(desired) }]).await?;
        assert_matches!(refused.as_slice(), [DnsError::Unsupported { .. }], "Route 53 changes no protected set");

        assert_eq!(zone.apex_ttls().await?, BTreeMap::from([(RecordType::NS, 172_800), (RecordType::SOA, 900)]));
        let (alias, routed) = (Content::Alias { target: "d111.cloudfront.net.".to_owned() }, Content::Routed { policies: vec!["Weight".to_owned()] });
        let rows = zone.contents().await?.into_iter().map(|row| (row.observed.key, row.observed.content)).collect_vec();
        assert_eq!(rows, [(printer()?.key().clone(), Content::Set(printer()?)), ("shop.example.com. A".parse()?, alias), ("www.example.com. A".parse()?, routed)]);
        Ok(())
    })
}

#[test]
fn a_change_repeats_an_octal_escape_and_puts_the_name_servers_of_the_apex_in_place() -> Outcome {
    online(Answers(answer), async |internet| {
        let (zone, accepted) = (opened(internet).await?, Operation::new("/change/C1"));
        let servers = RecordSet::parse("example.com", "NS", Ttl::Seconds(300), ["ns-1.awsdns-01.com."])?;
        for desired in [printer()?.with_ttl(Ttl::Seconds(600))?, servers] {
            let previous = zone.records(Some(&BTreeSet::from([desired.key().clone()]))).await?;
            assert_eq!(zone.send(&[RecordChange { key: desired.key().clone(), previous, desired: Some(desired) }], None).await?, accepted);
        }
        assert_eq!(zone.set_apex_ttls(&BTreeMap::from([(RecordType::NS, 300), (RecordType::SOA, 900)])).await?, accepted, "Route 53 deletes no records of the apex");
        Ok(())
    })
}
