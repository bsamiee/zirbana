use url::Url;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Environment, cloudflare, grant, granted, ingress, postgres, route};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::deployment::{Deployment, Neighbor};
use crate::support::names::{BESIDE, HOST, TTL, in_zone};
use crate::support::programs::site;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_app_that_only_others_use_keeps_its_login_and_two_that_use_each_other_end_one_apply_after_the_other() -> Outcome {
    in_zone(Deployment::on("mutual", ["web", "edge"]), async |shop, _| {
        let ([web, edge], site, db) = (&shop.machines, site("site", "page"), postgres());
        let (first, second, lender) = (shop.beside(web, "first")?, shop.beside(edge, "second")?, site.clone().resources("db", &db));
        let (page, rows) = (site.select("web").address(), lender.select(&db).address()?);
        let public =
            |side: &Neighbor<'_>| -> Environment { side.production().networks(shop.office_of([side.machine])).zone(cloudflare::zone(HOST)).ingress(ingress(side.machine.entrance()).ttl(TTL)) };
        let one = |[beside, lent]: &[String; 2]| {
            let borrower = site.clone().env("PEER", granted::process(beside).public_url()).env("ROWS", granted::database(lent).url());
            first.backend().environments(public(&first).routes(route(&borrower)).grants(grant(&borrower, second.environment()))).apps(borrower)
        };
        let other = |[page]: &[String; 1]| {
            let lender = lender.clone().env("PEER", granted::process(page).public_url());
            let grants = [grant(&lender, first.environment()), grant(lender.select(&db), first.environment())];
            second.backend().environments(public(&second).routes(route(&lender).subdomain("beside")).grants(grants)).apps(lender)
        };
        let (borrowed, returned) = ([second.lends(&page), second.lends(&rows)], [first.lends(&page)]);
        first.declare(&one(&borrowed))?;
        first.apply().await?;
        second.declare(&other(&returned))?;
        second.apply().await?;
        first.borrows(borrowed, one).await?;
        second.borrows(returned, other).await?;
        for side in [&first, &second, &first, &second] {
            side.apply().await?;
        }
        let peers = [first.docker.inside(&page, "printenv PEER").await?, second.docker.inside(&page, "printenv PEER").await?].try_map(|url| Url::parse(&url))?;
        assert_eq!(peers.each_ref().map(Url::host_str), [Some(BESIDE), Some(HOST)], "the public URL of the other side");
        let (one, mut login) = (first.docker.copy(&page).await?, first.docker.inside(&page, "printenv ROWS").await?.parse::<Url>()?);
        login.set_query(None);

        first.deploy(&first.backend().environments(public(&first))).await?;
        assert_eq!(first.docker.newest(&page).await?, Some(one.clone()), "the other side uses the app that left the definition");
        second.converge().await?;
        let (network, client) = (format!("--network=container:{one}"), ServiceEngine::Postgres.image().to_string());
        let answer = web.exec(&["docker", "run", "--rm", &network, &client, "psql", login.as_str(), "-XAtc", "SELECT 1"])?;
        assert_eq!(answer, "1", "the login of an app that runs on for others, after an apply of the side that issued it");
        second.deploy(&second.backend().environments(public(&second))).await?;
        assert_eq!((first.docker.newest(&page).await?, second.docker.newest(&page).await?), (Some(one), None), "an app that runs on only for others holds no app of theirs");
        first.converge().await?;
        assert_eq!(first.docker.newest(&page).await?, None, "nobody uses the first app any more");
        Ok(())
    })
}
