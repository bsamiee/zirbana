use std::sync::Arc;

use itertools::Itertools;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::{Location, Operation, Owner, Provider, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Answers, Bytes, Internet, Outcome, Request, census, online};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{Publication, ZoneClient, zones::Zone};

// --- [FIXTURES] ------------------------------------------------------------------------

fn answer(request: &Request<Bytes>) -> Option<Value> {
    const NAME: &str = r"<Name>my\040printer._ipp._tcp.example.com.</Name>";
    const TEXT: &str = r"gr\303\274n";
    let body = str::from_utf8(request.body()).ok()?;
    let zone = |id: &str, caller: &str| format!("<HostedZone><Id>/hostedzone/{id}</Id><Name>example.com.</Name><CallerReference>{caller}</CallerReference></HostedZone>");
    let manual = |id: &str| zone(id, "0f0f2c5e-6f0b-4d0c-9d3a-6c5a1c0e7a11");
    let (operation, answered) = match (request.method().as_str(), request.uri().path().trim_start_matches("/2013-04-01/")) {
        ("GET", "hostedzone") => ("ListHostedZones", format!("<HostedZones>{}{}</HostedZones><IsTruncated>false</IsTruncated><MaxItems>100</MaxItems>", manual("HELD"), manual("GONE"))),
        ("GET", "hostedzone/HELD") => ("GetHostedZone", manual("HELD")),
        ("GET", "hostedzone/ORIGINAL" | "hostedzone/RELEASED") => {
            let id = request.uri().path().rsplit('/').next()?;
            ("GetHostedZone", zone(id, &Owner::name("zone", Uuid::from_u128(4))))
        }
        ("POST", "tags/hostedzone") if body.contains("RELEASED") => {
            let tag = format!("<Tag><Key>{}</Key><Value>{}</Value></Tag>", Owner::KEY, Owner::NOBODY);
            let data = format!("<ResourceTagSet><ResourceType>hostedzone</ResourceType><ResourceId>RELEASED</ResourceId><Tags>{tag}</Tags></ResourceTagSet>");
            ("ListTagsForResources", format!("<ResourceTagSets>{data}</ResourceTagSets>"))
        }
        ("POST", "tags/hostedzone") if !body.contains("GONE") => ("ListTagsForResources", "<ResourceTagSets></ResourceTagSets>".to_owned()),
        ("GET", "hostedzone/HELD/rrset") => {
            let set =
                format!("<ResourceRecordSet>{NAME}<Type>TXT</Type><TTL>300</TTL><ResourceRecords><ResourceRecord><Value>\"{TEXT}\"</Value></ResourceRecord></ResourceRecords></ResourceRecordSet>");
            ("ListResourceRecordSets", format!("<ResourceRecordSets>{set}</ResourceRecordSets><IsTruncated>false</IsTruncated><MaxItems>300</MaxItems>"))
        }
        ("POST", "hostedzone/HELD/rrset") if [NAME, TEXT].iter().all(|text| body.matches(text).count() == 2) =>
            ("ChangeResourceRecordSets", "<ChangeInfo><Id>/change/C1</Id><Status>PENDING</Status><SubmittedAt>2026-12-24T00:00:00Z</SubmittedAt></ChangeInfo>".to_owned()),
        _ => return None,
    };
    Some(json!(format!("<{operation}Response>{answered}</{operation}Response>")))
}

async fn account(internet: &Internet) -> Account {
    let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-east-1")).await;
    Account::new(&config.into_builder().endpoint_url(&internet.address).build(), Location::default())
}

fn publication(zone: &ZoneClient, held: &RecordSet, desired: RecordSet) -> Publication { Publication::new(zone.zone().clone(), Uuid::from_u128(4), vec![held.clone()]).next(vec![desired]) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_zone_made_by_hand_has_no_owner_and_one_deleted_meanwhile_ends_no_listing() -> Outcome {
    online(Answers(answer), async |internet| {
        let zones = census::<Zone>(&account(internet).await).await?;
        assert_eq!(zones.into_iter().map(|zone| (zone.identity.id, zone.owner)).collect_vec(), [("HELD".to_owned(), None)]);
        Ok(())
    })
}

#[test]
fn a_released_zone_does_not_regain_its_original_owner() -> Outcome {
    online(Answers(answer), async |internet| {
        let account = Arc::new(account(internet).await);
        let owner = async |id: &str| Ok::<_, zirbana_dns::DnsError>(ZoneClient::open(account.clone(), "example.com", Some(id)).await?.zone().owner.clone());
        assert_eq!(owner("ORIGINAL").await?, Some(Owner::Request(Uuid::from_u128(4))), "an untagged zone belongs to its creator");
        assert_eq!(owner("RELEASED").await?, None, "the release takes precedence over the caller reference");
        Ok(())
    })
}

#[test]
fn an_octal_escape_is_read_and_written_as_its_octet() -> Outcome {
    online(Answers(answer), async |internet| {
        let zone = ZoneClient::open(Arc::new(account(internet).await), "example.com", Some("HELD")).await?;
        let held = RecordSet::parse(r"my\032printer._ipp._tcp.example.com", "TXT", Ttl::Seconds(300), ["\"grün\""])?;
        assert_eq!(zone.plan(&publication(&zone, &held, held.clone()), false).await?.changes(), [], "what the zone holds is the set we published");
        let later = held.clone().with_ttl(Ttl::Seconds(600))?;
        let operations = zone.publish(&publication(&zone, &held, later), false).await?;
        assert_eq!(operations, [Operation::new(Provider::Aws, json!("/change/C1"))], "Route 53 accepted the rewritten record set");
        Ok(())
    })
}
