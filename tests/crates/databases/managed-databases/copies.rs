use core::assert_matches;
use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use zirbana_accounts::{Lookup, Owner, Provider, Refusal};
use zirbana_accounts_tests::{Outcome, Shelf, bought};
use zirbana_managed_databases::copies::{Copied, CopyOrder};
use zirbana_managed_databases::servers::Point;
use zirbana_managed_databases::{Transport, Trust};

use crate::suppliers::{CLUSTER, LIMIT, OWNER, REMOVAL, TAKEN, cloud_sql, clusters, flexible_servers, opened, range, served, stocked, supplied};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_copy_is_prepared_from_data_its_source_still_has() -> Outcome {
    supplied(Provider::Digitalocean, async |_, service, _| {
        let (source, now) = (stocked(service).await?, Timestamp::now());
        for (point, is_there) in [
            (Point::Time(now - SignedDuration::from_hours(24)), true),
            (Point::Time(now - SignedDuration::from_hours(8 * 24)), false),
            (Point::Time(now + SignedDuration::from_hours(1)), false),
            (Point::Backup(TAKEN.to_owned()), true),
            (Point::Backup("2026-12-27T03:00:00Z".to_owned()), false),
        ] {
            let prepared = CopyOrder::prepare(&source, point.clone(), None).await;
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
    served(Provider::Digitalocean, shelf, async |_, service, servers| {
        let (source, backup, sources) = (stocked(service).await?, Point::Backup(TAKEN.to_owned()), BTreeSet::from([range("203.0.113.9")]));
        let [taken, expires_at] = [TAKEN.parse()?, "2127-01-01T00:00:00Z".parse()?];
        let late = CopyOrder::prepare(&source, backup.clone(), Some(taken)).await.err().and_then(|error| error.refusal());
        assert_matches!(late, Some(Refusal::State(_)), "a copy that would end before it is made");
        let order = CopyOrder { sources: Some(sources.clone()), ..CopyOrder::prepare(&source, backup, Some(expires_at)).await? };
        let copy = opened(service, &bought(servers, order.request("copy"), OWNER).await?, Some(OWNER)).await?;
        let Copied { client, administrator, cutoff } = order.complete(copy, REMOVAL, LIMIT).await?;
        assert_eq!((client.server.observed.expires_at, client.server.observed.sources), (Some(expires_at), Some(sources)));
        assert_eq!((administrator.login.user.as_str(), administrator.database.as_str(), administrator.transport), ("doadmin", "defaultdb", Transport::Tls(Trust::Public)));
        assert_eq!(cutoff, taken..=taken, "time of the data in a restored backup");
        Ok(())
    })
}

#[test]
fn an_azure_copy_gets_the_parameters_its_restore_leaves_out_and_restarts_for_them() -> Outcome {
    let shelf = Arc::new(Shelf::azure(flexible_servers));
    served(Provider::Azure, Arc::clone(&shelf), async |_, service, servers| {
        let order = CopyOrder::prepare(&stocked(service).await?, Point::Latest, Some("2127-01-01T00:00:00Z".parse()?)).await?;
        let copy = opened(service, &bought(servers, order.request("copy"), OWNER).await?, Some(OWNER)).await?;
        let Copied { client, .. } = order.complete(copy, REMOVAL, LIMIT).await?;
        let place = format!("{}/configurations", client.server.identity.id);
        let state = |parameter: &Value| json!([parameter["name"], parameter["properties"]["value"], parameter["properties"]["isConfigPendingRestart"]]);
        let parameters = shelf.change(|objects| objects.rows(&place).map(|(_, parameter)| state(parameter)).collect::<Vec<_>>());
        assert_eq!(parameters, [json!(["azure.extensions", "VECTOR", false]), json!(["shared_preload_libraries", "pg_cron", false])], "values, and whether they wait for a restart");
        Ok(())
    })
}

#[test]
fn a_failed_copy_of_a_cloud_sql_server_is_discarded_without_a_backup() -> Outcome {
    let copy = Owner::name("copy", OWNER);
    let failed = json!({ "name": copy, "state": "FAILED", "settings": { "tier": "db-custom-2-7680", "dataDiskSizeGb": "100" } });
    let place = format!("v1/projects/shop/instances/{copy}");
    let shelf = Shelf::google(move |objects| {
        cloud_sql(objects);
        objects.stock(&place, &failed);
    });
    served(Provider::Google, shelf, async |_, service, servers| {
        let source = opened(service, &servers.read(Lookup::Id("other")).await?.ok_or("the source is missing")?, None).await?;
        let expires_at = Timestamp::from_second(Timestamp::now().as_second() + 3_600)?;
        let order = CopyOrder::prepare(&source, Point::Latest, Some(expires_at)).await?;
        let failed = opened(service, &servers.read(Lookup::Id(&copy)).await?.ok_or("the failed copy is missing")?, Some(OWNER)).await?;
        order.discard(servers, &failed.reference, REMOVAL, LIMIT).await?;
        assert_eq!((servers.read(Lookup::Id(&copy)).await?, service.backups(&copy).await?), (None, Vec::new()), "the failed copy, and its backups");
        Ok(())
    })
}
