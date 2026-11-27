use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_resolver::{placed, secrets};
use zirbana_types::Refusal;

use crate::document::checked;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("the document's check or placement refused it: {0:?}")]
    Refused(NEVec<Refusal>),
    #[error("the document holds no environment")]
    Absent,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[rstest]
#[case::owned_machine_and_a_running_app(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "network": "tailscale.tailnet",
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
        "the backend wants credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
        "the backend wants credential `CLOUDFLARE_API_TOKEN`",
        "the backend wants secret `ZIRBANA_ROOT_KEY`",
        "`portfolio.stripeKey` wants secret `ZIRBANA_STRIPE_KEY`",
        "`machine:web-1` wants secret `ZIRBANA_MACHINE_WEB_1_KEY`",
    ]
)]
#[case::rented_machine_with_a_zone_and_a_backup_beside_an_app_that_runs_elsewhere(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "network": "tailscale.tailnet",
        "forms": ["cloudflare.r2"],
        "apps": [
            { "id": "app:portfolio", "source": { "node": { "folder": "./apps/portfolio" } }, "settings": { "stripeKey": "secret" }, "processes": { "web": {} } },
            { "id": "app:worker", "source": { "node": { "folder": "./apps/worker" } }, "processes": { "work": {} } }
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
        "the backend wants credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
        "the backend wants credential `CLOUDFLARE_API_TOKEN`",
        "the backend wants secret `ZIRBANA_ROOT_KEY`",
        "`machine:web` wants credential `DIGITALOCEAN_TOKEN`, or `DIGITALOCEAN_ACCESS_TOKEN`",
        "`environment:production` wants credential `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`",
    ]
)]
#[case::machineless_environment_of_a_backend_with_machines(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "network": "tailscale.tailnet",
        "forms": ["cloudflare.r2"],
        "environments": [
            { "id": "environment:production" },
            { "id": "environment:staging", "machines": [{ "id": "machine:stage", "capacity": { "ssh": { "host": "203.0.113.8" } } }] }
        ]
    }"#,
    &[
        "the backend wants credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
        "the backend wants credential `CLOUDFLARE_API_TOKEN`",
        "the backend wants secret `ZIRBANA_ROOT_KEY`",
    ]
)]
#[case::instance_at_a_vendor_form(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "environments": [{ "id": "environment:production", "forms": ["cloudflare.r2"], "instances": [{ "part": "bucket", "id": "instance:files" }] }]
    }"#,
    &["`environment:production` wants credential `CLOUDFLARE_API_TOKEN`"]
)]
#[case::vendor_form_no_instance_takes(
    r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production", "forms": ["cloudflare.r2"] }] }"#,
    &[]
)]
#[case::zone_of_a_machineless_backend(
    r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production", "zone": { "cloudflare.zone": { "id": "zone:example.com" } } }] }"#,
    &["`zone:example.com` wants credential `CLOUDFLARE_API_TOKEN`"]
)]
fn each_secret_an_environment_wants_is_named_with_its_first_reader_in_document_order(#[case] text: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let document = checked(text)?.map_err(Failure::Refused)?;
    let environment = document.environments.first().ok_or(Failure::Absent)?;
    let placement = placed(&document, environment).map_err(Failure::Refused)?;
    let wanted = secrets(&document, environment, &placement).into_iter().map(|(secret, reader)| format!("{reader} wants {secret}")).collect::<BTreeSet<_>>();
    assert_eq!(wanted, want.iter().map(ToString::to_string).collect(), "{text}");
    Ok(())
}
