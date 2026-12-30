use core::error::Error;
use core::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use reqwest::{Certificate, Client, Response, tls::TlsInfo};
use serde_json::json;
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};
use zirbana_accounts_tests::Outcome;
use zirbana_docker_tests::Outage;

use super::controllers::impatient;
use super::entrances::{HOST, SERVE, entered, page, public, with_names};
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, eventually, undisturbed};
use crate::support::machines::Machine;
use crate::support::names::{AUTHORITY, text};

// --- [VALUES] --------------------------------------------------------------------------

const UNATTENDED: Duration = Duration::from_mins(4);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn certificate(entrance: &Machine, root: &Certificate) -> Outcome<String> {
    let visitor = Client::builder().no_proxy().tls_certs_only([root.clone()]).tls_info(true).resolve(HOST, (entrance.address(), 443).into()).timeout(Duration::from_secs(5)).build()?;
    let answer = visitor.get(format!("https://{HOST}/")).send().await.and_then(Response::error_for_status).map_err(|error| format!("a visitor gets nothing from {}: {error:?}", entrance.name()))?;
    let leaf = answer.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).map(|leaf| BASE64_STANDARD.encode(leaf)).ok_or("the visitor saw no certificate")?;
    let page = answer.text().await?;
    (page == "page").ok_or_else(|| format!("a visitor gets {page:?} from {}", entrance.name()))?;
    Ok(format!("-----BEGIN CERTIFICATE-----\n{leaf}\n-----END CERTIFICATE-----\n"))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_entrance_serves_on_and_renews_its_certificate_while_the_other_has_no_power_and_both_serve_it_after_that() -> Outcome {
    let systems = Runtime::new()?;
    let shop = systems.block_on(async { Deployment::on("renewal", ["web", "edge"]).await?.with_shared_state().await })?;
    with_names(&shop, async |site| {
        let ([web, edge], names) = (&shop.machines, site.names);
        let root = names.start_authority(&shop.network).await?;
        let account = json!({ "email": "ops@example.test", "authority": { "directory": format!("https://{AUTHORITY}/dir") }, "profile": "default" });
        let environment = json!({
            "machines": shop.machines.each_ref().map(impatient).as_slice(),
            "networks": shop.networks(),
            "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }],
            "routes": [{ "target": SERVE }]
        });
        let ingress = with(entered([web, edge]), &json!({ "certificates": account }));
        shop.define(&page(), &with(public(SERVE, &ingress, &json!({})), &environment))?;
        site.converge().await?;
        let issued = certificate(edge, &root).await?;
        assert_eq!(certificate(web, &root).await?, issued, "each entrance has a certificate of its own");
        names.guide(edge)?;
        shop.install_controller(edge).await?;

        let leads_to = async |entrance: &Machine| {
            let records = names.records().await;
            let is_led = records.iter().any(|record| text(record, "name") == HOST && text(record, "content").parse() == Ok(entrance.address()));
            is_led.ok_or_else(|| format!("{HOST} does not lead to {}: {records:?}", entrance.name()))
        };
        let visit = async || {
            leads_to(edge).await?;
            certificate(edge, &root).await.map(drop)
        };
        let losing_power = async {
            let outage = web.interrupt(Outage::PowerLoss).await?;
            names.suggest_renewal(&issued).await?;
            let renewed = async {
                while certificate(edge, &root).await? == issued {
                    sleep(Duration::from_secs(1)).await;
                }
                Ok::<_, Box<dyn Error>>(())
            };
            timeout(UNATTENDED, renewed).await.map_err(|elapsed| format!("nobody renewed the certificate: {elapsed}"))??;
            assert!(!web.system.is_running()?, "the certificate was renewed while both entrances had power");

            outage.end().await?;
            let returned = async || {
                leads_to(web).await?;
                let [returned, renewed] = [certificate(web, &root).await?, certificate(edge, &root).await?];
                Ok((returned == renewed && returned != issued).ok_or_else(|| format!("{} serves\n{returned}and {}\n{renewed}after\n{issued}", web.name(), edge.name()))?)
            };
            eventually(returned).await
        };
        undisturbed(visit, losing_power).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
        Ok(())
    })
}
