use itertools::Itertools;
use rstest::rstest;
use zirbana::errors::{Refusal, Subject};
use zirbana::reference::{Kind, Owner, ZoneId};
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::accounts::requirements::{Scope, input_variables, required, unheld};

use super::{Failure, observed, solved};
use crate::document::{decode, thing};

// --- [REQUIREMENTS] --------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Operation {
    Access,
    Backup,
    Deploy,
}

struct Required {
    first: Operation,
    owner: Subject,
    value: Secret,
}

fn credential(owner: Subject, scope: Option<&str>, sets: &'static [&'static [&'static str]], first: Operation) -> Result<Required, Refusal> {
    Ok(Required { first, owner, value: Secret::Credential { scope: scope.map(str::parse).transpose()?, sets } })
}

fn named(owner: Subject, name: &str, first: Operation) -> Result<Required, Refusal> { Ok(Required { first, owner, value: Secret::Named(name.parse()?) }) }

// --- [SECRETS] -------------------------------------------------------------------------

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
    || Ok(vec![
        credential(Subject::Backend, None, &[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]], Operation::Deploy)?,
        credential(Subject::Backend, None, &[&["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT"]], Operation::Access)?,
        named(Subject::Backend, "ZIRBANA_ROOT_KEY", Operation::Access)?,
        named(Subject::Owner(Owner::App { app: "app:portfolio".parse()?, key: "stripeKey".parse()? }), "ZIRBANA_APP_PORTFOLIO__STRIPE_KEY", Operation::Deploy)?,
        named(thing(Kind::Machine, "web-1")?, "ZIRBANA_MACHINE_WEB_1_KEY", Operation::Access)?,
    ]),
    Some((
        &["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", "R2_SESSION_TOKEN", "TAILSCALE_API_KEY", "TAILSCALE_OAUTH_CLIENT_ID",
            "TAILSCALE_OAUTH_CLIENT_SECRET", "ZIRBANA_APP_PORTFOLIO__STRIPE_KEY", "ZIRBANA_MACHINE_WEB_1_KEY", "ZIRBANA_ROOT_KEY"][..],
        &["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", "TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET",
            "ZIRBANA_MACHINE_WEB_1_KEY", "ZIRBANA_ROOT_KEY"][..]
    ))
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
    || Ok(vec![
        credential(Subject::Backend, None, &[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]], Operation::Deploy)?,
        credential(Subject::from(&"zone:example.com".parse::<ZoneId>()?), None, &[&["CLOUDFLARE_API_TOKEN"]], Operation::Access)?,
        credential(thing(Kind::Machine, "web")?, None, &[&["DIGITALOCEAN_TOKEN"], &["DIGITALOCEAN_ACCESS_TOKEN"]], Operation::Access)?,
        credential(thing(Kind::Environment, "production")?, None, &[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]], Operation::Backup)?,
        credential(thing(Kind::Instance, "object-storage-app-worker-assets")?, Some("MEDIA"), &[&["SPACES_KEY", "SPACES_SECRET"]], Operation::Deploy)?,
    ])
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
    || Ok(vec![
        credential(Subject::Backend, None, &[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]], Operation::Deploy)?,
    ])
)]
#[case::instance_at_a_vendor_form(
    r#"{
        "schema": "<version>",
        "backend": "tools",
        "environments": [{ "id": "environment:production", "forms": ["cloudflare.r2"], "instances": [{ "part": "bucket", "id": "instance:files" }] }]
    }"#,
    || Ok(vec![credential(thing(Kind::Instance, "files")?, None, &[&["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT"]], Operation::Deploy)?])
)]
#[case::vendor_form_no_instance_takes(
    r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production", "forms": ["cloudflare.r2"] }] }"#,
    || Ok(vec![])
)]
#[case::zone_of_a_machineless_backend(
    r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production", "zone": { "cloudflare.zone": { "id": "zone:example.com" } } }] }"#,
    || Ok(vec![credential(Subject::from(&"zone:example.com".parse::<ZoneId>()?), None, &[&["CLOUDFLARE_API_TOKEN"]], Operation::Access)?])
)]
fn each_operation_requests_only_the_inputs_of_its_owners(
    #[case] text: &str,
    #[case] want: fn() -> Result<Vec<Required>, Refusal>,
    #[case(default(None))] variables: Option<(&[&str], &[&str])>,
) -> Result<(), Failure> {
    let document = decode(text)?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let placement = solved(&document, environment, observed(environment))?;
    let expected = want()?;
    let expected = |operation| expected.iter().filter(|requirement| requirement.first <= operation).map(|requirement| (requirement.value.clone(), requirement.owner.clone())).collect();
    let actual = [Scope::Access, Scope::Backup, Scope::deploy(&placement)].map(|scope| required(&document, environment, scope));
    assert_eq!(actual, [Operation::Access, Operation::Backup, Operation::Deploy].map(expected), "{text}");
    variables
        .map(|(expected_vars, supplied)| -> Result<(), Refusal> {
            let deployed = &actual[2];
            assert_eq!(input_variables(deployed).iter().map(AsRef::as_ref).counts(), expected_vars.iter().copied().counts());
            let within = thing(Kind::Environment, "production")?;
            let missing = unheld(deployed.iter().cloned(), |name| supplied.contains(&name), false, &within);
            let expected_refusal = Refusal::Unresolved {
                subject: Subject::Owner(Owner::App { app: "app:portfolio".parse()?, key: "stripeKey".parse()? }),
                names: Subject::Secret(Secret::Named("ZIRBANA_APP_PORTFOLIO__STRIPE_KEY".parse()?).to_string()),
                within: within.into(),
            };
            assert_eq!(missing, Err(nonempty_collections::nev![expected_refusal]));
            Ok(())
        })
        .transpose()?;
    Ok(())
}
