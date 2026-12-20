use std::collections::BTreeSet;

use rstest::rstest;
use zirbana_plan::secrets::{access_secrets, secrets};

use super::{Failure, observed, solved};
use crate::document::decode;

#[rstest]
#[case::owned_machine_and_a_running_app(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "network": {"tailscale.tailnet":{"tailnet":"example.org"}},
        "state": {"cloudflare.r2": {"bucket": "company-state"}},
        "forms": ["cloudflare.r2"],
        "apps": [
            {
                "id": "app:portfolio",
                "source": { "node": { "folder": "./apps/portfolio" } },
                "settings": { "logLevel": { "setting": "info" }, "stripeKey": "secret" },
                "processes": { "web": {} }
            }
        ],
        "environments": [{ "id": "environment:production", "machines": [{ "id": "machine:web-1", "capacity": { "ssh": { "host": "203.0.113.7" } } }] }]
    }"#,
    &[
        ("the backend wants credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`", false),
        ("the backend wants secret `ZIRBANA_ROOT_KEY`", true),
        ("`portfolio.stripeKey` wants secret `ZIRBANA_APP_PORTFOLIO__STRIPE_KEY`", false),
        ("`machine:web-1` wants secret `ZIRBANA_MACHINE_WEB_1_KEY`", true),
    ]
)]
#[case::rented_machine_with_a_zone_and_a_backup_beside_an_app_that_runs_elsewhere(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "network": {"tailscale.tailnet":{"tailnet":"example.org"}},
        "forms": [{"digitalocean.spaces":{"region":"sfo3","credential":"MEDIA"}}],
        "apps": [
            { "id": "app:portfolio", "source": { "node": { "folder": "./apps/portfolio" } }, "settings": { "stripeKey": "secret" }, "processes": { "web": {} } },
            { "id": "app:worker", "source": { "node": { "folder": "./apps/worker" } }, "processes": { "work": {} }, "needs": {"assets":{"bucket":{}}} }
        ],
        "environments": [
            {
                "id": "environment:production",
                "zone": { "cloudflare.zone": { "id": "zone:example.com" } },
                "machines": [{ "id": "machine:web", "capacity": { "digitalocean.server": { "size": "s-1vcpu-1gb", "region": "nyc3" } } }],
                "backup": { "backblaze.b2": { "bucket": "tools-backup" } },
                "apps": ["app:worker"]
            }
        ]
    }"#,
    &[
        ("the backend wants credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`", false),
        ("`zone:example.com` wants credential `CLOUDFLARE_API_TOKEN`", true),
        ("`machine:web` wants credential `DIGITALOCEAN_TOKEN`, or `DIGITALOCEAN_ACCESS_TOKEN`", true),
        ("`environment:production` wants credential `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`", false),
        ("`instance:object-storage-app-worker-assets` wants credential `MEDIA_SPACES_KEY` with `MEDIA_SPACES_SECRET`", false),
    ]
)]
#[case::machineless_environment_of_a_backend_with_machines(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "network": {"tailscale.tailnet":{"tailnet":"example.org"}},
        "forms": ["cloudflare.r2"],
        "environments": [
            { "id": "environment:production" },
            { "id": "environment:staging", "machines": [{ "id": "machine:stage", "capacity": { "ssh": { "host": "203.0.113.8" } } }] }
        ]
    }"#,
    &[
        ("the backend wants credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`", false),
    ]
)]
#[case::instance_at_a_vendor_form(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "environments": [{ "id": "environment:production", "forms": ["cloudflare.r2"], "instances": [{ "part": "bucket", "id": "instance:files" }] }]
    }"#,
    &[("`instance:files` wants credential `R2_ACCESS_KEY_ID` with `R2_SECRET_ACCESS_KEY` with `R2_ENDPOINT`", false)]
)]
#[case::vendor_form_no_instance_takes(
    r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production", "forms": ["cloudflare.r2"] }] }"#,
    &[]
)]
#[case::zone_of_a_machineless_backend(
    r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production", "zone": { "cloudflare.zone": { "id": "zone:example.com" } } }] }"#,
    &[("`zone:example.com` wants credential `CLOUDFLARE_API_TOKEN`", true)]
)]
fn shared_credentials_keep_each_recipient(#[case] text: &str, #[case] want: &[(&str, bool)]) -> Result<(), Failure> {
    let document = decode(text)?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let placement = solved(&document, environment, observed(environment))?;
    let required = secrets(&document, environment, &placement).into_iter().map(|(secret, reader)| format!("{reader} wants {secret}")).collect::<BTreeSet<_>>();
    let access = access_secrets(&document, environment).into_iter().map(|(secret, reader)| format!("{reader} wants {secret}")).collect::<BTreeSet<_>>();
    assert_eq!(required, want.iter().map(|&(request, _)| request.to_owned()).collect(), "{text}");
    assert_eq!(access, want.iter().filter(|(_, inspect)| *inspect).map(|&(request, _)| request.to_owned()).collect(), "{text}");
    Ok(())
}
