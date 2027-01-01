use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use zirbana_accounts::{Lookup, Owner, Provider, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, bought, online};
use zirbana_managed_databases::copies::{Copied, CopyOrder, Cutoff};
use zirbana_managed_databases::servers::{Billing, Engine, Login, Origin, Point, Server};
use zirbana_managed_databases::{ServerClient, Trust};

use crate::scenarios::{CLUSTER, LIMIT, OWNER, REMOVAL, TAKEN, capacity, clusters, flexible_servers, instances, opened, order, range, service, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const HOUR: NonZero<u64> = NonZero::new(3_600).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn completed(internet: &Internet, order: &CopyOrder, copy: &ServerClient, password: Option<&SecretString>) -> Outcome<Copied> {
    let copied = order.complete(copy.clone(), password, REMOVAL, LIMIT).await?;
    internet.written();
    order.complete(copy.clone(), password, REMOVAL, LIMIT).await?;
    assert_eq!(internet.written(), 1, "writes of a copy that is completed again, which only renews its administrator");
    Ok(copied)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_copy_is_prepared_from_data_its_source_still_has() -> Outcome {
    supplied(Provider::Digitalocean, async |_, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let source = opened(&service, &servers.read(Lookup::Id(CLUSTER)).await?.ok_or("the source is missing")?, None).await?;
        let now = Timestamp::now();
        for (point, is_there) in [
            (Point::Time(now - SignedDuration::from_hours(24)), true),
            (Point::Time(now - SignedDuration::from_hours(8 * 24)), false),
            (Point::Time(now + SignedDuration::from_hours(1)), false),
            (Point::Backup(TAKEN.to_owned()), true),
            (Point::Backup("2026-12-27T03:00:00Z".to_owned()), false),
        ] {
            let prepared = CopyOrder::prepare(&source, point.clone()).await;
            assert_eq!(prepared.map(|order| order.point).map_err(|error| error.refusal().is_some()), is_there.then_some(point).ok_or(true));
        }
        Ok(())
    })
}

#[test]
fn a_copy_has_an_end_sources_and_an_administrator_of_its_own() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        clusters(objects);
        objects.edit(&format!("databases/{CLUSTER}"), &json!({ "engine": "advanced_pg" }));
    });
    online(shelf, async |internet| {
        let service = service(Provider::Digitalocean, internet).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let source = opened(&service, &servers.read(Lookup::Id(CLUSTER)).await?.ok_or("the source is missing")?, None).await?;
        let (taken, expires_at, sources) = (TAKEN.parse()?, "2127-01-01T00:00:00Z".parse()?, BTreeSet::from([range("203.0.113.9")]));
        let present = CopyOrder::prepare(&source, Point::Backup(TAKEN.to_owned())).await?;
        assert!(present.clone().temporary(&*service, taken).is_err_and(|error| error.refusal().is_some()), "a copy that would end before it is made");
        let order = CopyOrder { sources: Some(sources.clone()), ..present.temporary(&*service, expires_at)? };
        let copy = opened(&service, &bought(servers, order.request("copy"), OWNER).await?, Some(OWNER)).await?;
        let Copied { client, administrator, cutoff } = completed(internet, &order, &copy, None).await?;
        assert_eq!((client.server.observed.expires_at, client.server.observed.sources), (Some(expires_at), Some(sources)));
        assert_eq!((administrator.login.user.as_str(), administrator.database.as_str(), administrator.trust), ("doadmin", "defaultdb", Trust::PublicRoots));
        assert_eq!(cutoff, Cutoff { earliest: taken, latest: taken }, "time of the data in a restored backup");
        Ok(())
    })
}

#[test]
fn a_failed_copy_of_a_cloud_sql_server_is_discarded_without_a_backup() -> Outcome {
    let shelf = Shelf::google(|objects| {
        instances(objects);
        let copy = Owner::name("copy", OWNER);
        let settings = json!({ "tier": "db-custom-2-7680", "dataDiskSizeGb": "100" });
        objects.stock(&format!("v1/projects/shop/instances/{copy}"), &json!({ "name": copy, "state": "FAILED", "settings": settings }));
    });
    online(shelf, async |internet| {
        let (service, copy) = (service(Provider::Google, internet).await?, Owner::name("copy", OWNER));
        let servers: &dyn Supplier<Server> = &*service;
        let source = opened(&service, &servers.read(Lookup::Id("other")).await?.ok_or("the source is missing")?, None).await?;
        let order = CopyOrder::prepare(&source, Point::Latest).await?.temporary(&*service, "2127-01-01T00:00:00Z".parse()?)?;
        order.discard(servers, "copy", OWNER, REMOVAL, LIMIT).await?;
        assert_eq!((servers.read(Lookup::Id(&copy)).await?, service.backups(&copy).await?), (None, Vec::new()), "the failed copy, and its backups");
        Ok(())
    })
}

#[test]
fn an_azure_copy_gets_the_parameters_its_restore_leaves_out() -> Outcome {
    let shelf = Arc::new(Shelf::azure(flexible_servers));
    online(Arc::clone(&shelf), async |internet| {
        let service = service(Provider::Azure, internet).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let login = Login { user: "deploy".to_owned(), password: SecretString::from("secret") };
        let origin = Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: Some(&login) };
        let original = bought(servers, order("orders", origin, &capacity("Standard_D2s_v3", Some(2), Some(100))), OWNER).await?;
        let parameters = BTreeMap::from([("azure.extensions", "VECTOR"), ("shared_preload_libraries", "pg_cron")].map(|(name, value)| (name.to_owned(), value.to_owned())));
        service.configure(&original, &parameters, OWNER, LIMIT).await?;
        let source = opened(&service, &original, Some(OWNER)).await?;
        let order = CopyOrder::prepare(&source, Point::Latest).await?.temporary(&*service, "2127-01-01T00:00:00Z".parse()?)?;
        let copy = opened(&service, &bought(servers, order.request("copy"), REMOVAL).await?, Some(REMOVAL)).await?;
        let Copied { client, .. } = completed(internet, &order, &copy, Some(&login.password)).await?;
        assert_eq!(service.parameters(&client.server).await?, parameters, "parameters of the copy");
        let library = format!("{}/configurations/shared_preload_libraries", client.server.identity.id.trim_start_matches('/').to_ascii_lowercase());
        let is_pending = shelf.change(|objects| objects.get(&library).and_then(|parameter| parameter.pointer("/properties/isConfigPendingRestart")?.as_bool()));
        assert_eq!(is_pending, Some(false), "whether the library still waits for a restart");
        Ok(())
    })
}

#[rstest]
#[case::rds_restore_to_a_time(Billing { includes_creation: true, minimum_seconds: 600, .. }, [1_200, 60], 1_260)]
#[case::rds_restore_of_a_snapshot(Billing { minimum_seconds: 600, .. }, [1_200, 60], 600)]
#[case::digitalocean_after_one_minute(Billing { includes_creation: true, increment_seconds: HOUR, .. }, [0, 60], 3_600)]
#[case::digitalocean_in_its_second_hour(Billing { includes_creation: true, increment_seconds: HOUR, .. }, [900, 2_760], 7_200)]
#[case::cloud_sql(Billing { .. }, [300, 90], 90)]
fn a_copy_is_billed_by_the_rules_of_its_supplier(#[case] billing: Billing, #[case] times: [u64; 2], #[case] want: u64) {
    let [creation, service] = times.map(Duration::from_secs);
    assert_eq!(billing.billed(creation, service), Duration::from_secs(want));
}
