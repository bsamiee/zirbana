use std::collections::BTreeSet;

use rstest::rstest;
use zirbana::errors::Subject;
use zirbana_deployment::accounts::requirements::{Scope, required, unheld};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::{assert_refused, decode};

// --- [FIXTURES] ------------------------------------------------------------------------

const SHARED: &str = r#"{
    "schema": "<version>", "backend": "tools",
    "network": { "tailscale.tailnet": { "tailnet": "example.org" } },
    "state": { "cloudflare.r2": { "bucket": "company-state" } },
    "hosted": [{ "digitalocean.spaces": { "region": "sfo3" } }],
    "apps": [{
        "id": "app:portfolio", "source": { "node": { "path": "./portfolio", "secrets": ["NPM_TOKEN"] } },
        "settings": { "logLevel": "info", "stripeKey": { "secret": {} } }, "processes": { "web": {} }
    }],
    "environments": [{ "id": "environment:production", "machines": [
        { "id": "machine:web-1", "capacity": { "ssh": { "host": "203.0.113.7" } } },
        { "id": "machine:web-2", "capacity": { "ssh": { "host": "203.0.113.8" } }, "connection": { "identity": { "sshAgent": {} } } }
    ] }]
}"#;

const HOSTED: &str = r#"{
    "schema": "<version>", "backend": "tools",
    "hosted": [{ "digitalocean.spaces": { "region": "sfo3", "credential": "MEDIA" } }],
    "apps": [
        { "id": "app:portfolio", "source": { "node": { "path": "./portfolio", "secrets": ["NPM_TOKEN"] } }, "settings": { "stripeKey": { "secret": {} } }, "processes": { "web": {} } },
        { "id": "app:worker", "source": { "node": { "path": "./worker" } }, "processes": { "work": {} }, "resources": { "assets": { "bucket": {} } } }
    ],
    "environments": [{
        "id": "environment:production", "apps": ["app:worker"],
        "zone": { "cloudflare.zone": { "id": "zone:example.com" } },
        "machines": [{ "id": "machine:web", "capacity": { "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "nyc3" } } }],
        "backup": { "store": { "backblaze.b2": { "bucket": "tools-backup" } }, "schedule": { "every": "1d", "keep": "7d" } }
    }]
}"#;

const ELSEWHERE: &str = r#"{
    "schema": "<version>", "backend": "tools",
    "network": { "tailscale.tailnet": { "tailnet": "example.org" } },
    "environments": [{ "id": "environment:production" }, { "id": "environment:staging", "machines": [{ "id": "machine:stage", "capacity": { "ssh": { "host": "203.0.113.8" } } }] }]
}"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::shared_state_and_own_machines(
    SHARED,
    [
        &[("backend", "R2_ACCESS_KEY_ID"), ("backend", "ZIRBANA_ROOT_KEY"), ("machine:web-1", "ZIRBANA_MACHINE_WEB_1_KEY")][..],
        &[],
        &[("backend", "TAILSCALE_API_KEY"), ("app:portfolio", "NPM_TOKEN"), ("app:portfolio/setting:stripeKey", "ZIRBANA_APP_PORTFOLIO__STRIPE_KEY")],
    ]
)]
#[case::rented_machine_beside_an_app_that_runs_elsewhere(
    HOSTED,
    [
        &[("zone:example.com", "CLOUDFLARE_API_TOKEN"), ("machine:web", "DIGITALOCEAN_TOKEN")][..],
        &[("environment:production", "B2_APPLICATION_KEY_ID")],
        &[("instance:bucket-app-worker-assets", "MEDIA_SPACES_KEY")],
    ]
)]
#[case::machines_of_another_environment(ELSEWHERE, [&[][..], &[], &[("backend", "TAILSCALE_API_KEY")]])]
fn an_operation_asks_for_the_secrets_of_what_it_reaches(#[case] text: &str, #[case] added: [&[(&str, &str)]; 3]) -> Result<(), Box<dyn core::error::Error>> {
    let document = decode(text)?;
    let environment = document.environments.first().ok_or("the declared environment")?;
    let placement = solved(&document, environment, observed(environment))?;
    let asked = [Scope::Access, Scope::Backup, Scope::deploy(&placement.resources.instances)].map(|scope| {
        let wanted = required(&document, environment, scope).into_iter().map(|(secret, owner)| {
            let owner = if let Subject::Declared(address) = owner { address.to_string() } else { "backend".to_owned() };
            (owner, secret.variables().next().map_or_default(String::from))
        });
        wanted.collect::<BTreeSet<_>>()
    });
    let expected = [1, 2, 3].map(|operations| added.iter().take(operations).copied().flatten().map(|&(owner, variable)| (owner.to_owned(), variable.to_owned())).collect::<BTreeSet<_>>());
    assert_eq!(asked, expected, "access, backup and deployment of {text}");
    Ok(())
}

#[test]
fn one_complete_credential_is_enough_and_a_session_token_stays_optional() -> Result<(), Box<dyn core::error::Error>> {
    const HELD: [&str; 7] = ["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", "TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET", "ZIRBANA_MACHINE_WEB_1_KEY", "ZIRBANA_ROOT_KEY"];
    let document = decode(SHARED)?;
    let wanted = required(&document, document.environments.first().ok_or("the declared environment")?, Scope::Deploy(Vec::new()));
    assert!(wanted.iter().any(|(secret, _)| secret.variables().any(|variable| variable == "R2_SESSION_TOKEN")), "a session token is read where one is set");
    assert_refused(unheld(wanted, |name| HELD.contains(&name), false), &["`app:portfolio`", "`app:portfolio/setting:stripeKey`"], SHARED);
    Ok(())
}
