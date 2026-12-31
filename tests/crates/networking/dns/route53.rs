use std::{collections::BTreeSet, sync::Arc};

use itertools::Itertools;
use serde_json::{Value, json};
use zirbana_accounts::Operation;
use zirbana_accounts_tests::{Answers, Bytes, Internet, Outcome, Request, accounts, census, online};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{ApexTtls, Content, Zone};
use zirbana_dns::{DnsError, RecordChange, ZoneClient};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAME: &str = r"my\040printer._ipp._tcp.example.com.";
const TEXT: &str = r"gr\303\274n";
const SERVERS: [&str; 2] = ["ns-1.awsdns-01.com", "ns-2.awsdns-02.net"];

fn record_set(name: &str, kind: &str, parts: &str) -> String { format!("<ResourceRecordSet><Name>{name}</Name><Type>{kind}</Type>{parts}</ResourceRecordSet>") }

fn simple_set(name: &str, kind: &str, ttl: u32, value: &str) -> String {
    record_set(name, kind, &format!("<TTL>{ttl}</TTL><ResourceRecords><ResourceRecord><Value>{value}</Value></ResourceRecord></ResourceRecords>"))
}

fn answer(request: &Request<Bytes>) -> Option<Value> {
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

async fn opened(internet: &Internet) -> Result<ZoneClient, DnsError> { ZoneClient::open(Arc::new(accounts::aws(internet, "us-east-1").await), "example.com", Some("HELD")).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_zone_made_by_hand_has_no_owner_and_one_deleted_meanwhile_ends_no_listing() -> Outcome {
    online(Answers(answer), async |internet| {
        let zones = census::<Zone>(&accounts::aws(internet, "us-east-1").await).await?;
        let listed = zones.into_iter().map(|zone| (zone.identity.id, zone.owner, zone.observed.name_servers)).collect_vec();
        assert_eq!(listed, [("HELD".to_owned(), None, BTreeSet::from(SERVERS.map(str::to_owned)))]);
        Ok(())
    })
}

#[test]
fn a_zone_states_its_quota_its_protections_and_whether_it_is_signed() -> Outcome {
    online(Answers(answer), async |internet| {
        let zone = opened(internet).await?;
        let capacity = zone.capacity().await?;
        assert_eq!((capacity.limit, capacity.used, capacity.is_signed), (Some(10_000), Some(5), true));
        assert_eq!(capacity.protected, BTreeSet::from(["pay.example.com. A".parse::<RecordKey>()?]));
        let desired = RecordSet::parse("pay.example.com", "A", Ttl::Seconds(300), ["192.0.2.1"])?;
        let refused = zone.refusals(&[RecordChange { key: desired.key().clone(), previous: Vec::new(), desired: Some(desired) }]).await?;
        assert!(matches!(refused.as_slice(), [DnsError::Unsupported { .. }]), "Route 53 changes no protected set: {refused:?}");
        Ok(())
    })
}

#[test]
fn an_octal_escape_is_read_and_written_as_its_octet() -> Outcome {
    online(Answers(answer), async |internet| {
        let zone = opened(internet).await?;
        let held = RecordSet::parse(r"my\032printer._ipp._tcp.example.com", "TXT", Ttl::Seconds(300), ["\"grün\""])?;
        let rows = zone.records(Some(&BTreeSet::from([held.key().clone()]))).await?;
        assert_eq!(rows.iter().map(|row| row.observed.set()).collect::<Result<Vec<_>, _>>()?, [&held]);
        let change = RecordChange { key: held.key().clone(), previous: rows, desired: Some(held.with_ttl(Ttl::Seconds(600))?) };
        assert_eq!(zone.send(&[change], None).await?, Operation::new("/change/C1"), "Route 53 accepted the rewritten record set");
        Ok(())
    })
}

#[test]
fn an_alias_and_a_routing_policy_say_what_they_are() -> Outcome {
    online(Answers(answer), async |internet| {
        let rows = opened(internet).await?.contents().await?.into_iter().map(|row| (row.observed.key.to_string(), row.observed.content));
        let bound = rows.filter(|(_, content)| content.set().is_none()).collect_vec();
        let alias = Content::Alias { target: "d111.cloudfront.net.".to_owned() };
        assert_eq!(bound, [("shop.example.com. A".to_owned(), alias), ("www.example.com. A".to_owned(), Content::Routed { policies: vec!["Weight".to_owned()] })]);
        Ok(())
    })
}

#[test]
fn the_name_servers_of_the_apex_change_in_place() -> Outcome {
    online(Answers(answer), async |internet| {
        let zone = opened(internet).await?;
        let current = zone.apex_ttls().await?;
        assert_eq!(current, ApexTtls { name_servers: 172_800, start_of_authority: Some(900) });
        let accepted = Operation::new("/change/C1");
        assert_eq!(zone.set_apex_ttls(ApexTtls { name_servers: 300, ..current }).await?, accepted, "Route 53 deletes no records of the apex");
        let previous = zone.records(Some(&BTreeSet::from(["example.com. NS".parse()?]))).await?;
        let desired = RecordSet::parse("example.com", "NS", Ttl::Seconds(300), ["ns-1.awsdns-01.com."])?;
        assert_eq!(zone.send(&[RecordChange { key: desired.key().clone(), previous, desired: Some(desired) }], None).await?, accepted);
        Ok(())
    })
}
