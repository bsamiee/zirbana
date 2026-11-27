use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use rstest::rstest;
use secrecy::SecretString;
use zirbana_planner::secrets::unheld;
use zirbana_resolver::{placed, secrets};
use zirbana_types::{Name, Refusal, Subject};

use crate::document::checked;

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("the document's check or placement refused it: {0:?}")]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Name(#[from] Refusal),
    #[error("the document holds no environment `production`")]
    Absent,
}

const OWNED: &str = r#"{
    "schema": "<version>",
    "backend": "tools",
    "network": "tailscale.tailnet",
    "forms": ["doppler.project", "backblaze.b2"],
    "apps": [
        {
            "id": "app:portfolio",
            "source": { "node": { "folder": "./apps/portfolio" } },
            "settings": { "logLevel": { "setting": "info" }, "stripeKey": "secret" },
            "processes": { "web": { "entry": ["dist/server.js"] } }
        }
    ],
    "environments": [{ "id": "environment:production", "machines": [{ "id": "machine:web-1", "capacity": { "ssh": { "host": "203.0.113.7" } } }] }]
}"#;

const VENDORS: &str = r#"{
    "schema": "<version>",
    "backend": "tools",
    "network": "tailscale.tailnet",
    "forms": ["doppler.project", "cloudflare.r2"],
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
}"#;

fn formed(needs: &str) -> String {
    format!(
        r#"{{
    "schema": "<version>",
    "backend": "tools",
    "network": "tailscale.tailnet",
    "forms": ["doppler.project", "backblaze.b2"],
    "apps": [{{ "id": "app:portfolio", "source": {{ "node": {{ "folder": "./apps/portfolio" }} }}, "needs": {needs}, "processes": {{ "web": {{}} }} }}],
    "environments": [{{ "id": "environment:production", "machines": [{{ "id": "machine:web", "capacity": {{ "ssh": {{ "host": "203.0.113.7" }} }} }}], "forms": ["cloudflare.r2"] }}]
}}"#
    )
}

fn refused(text: &str, answer: &str) -> Result<BTreeSet<String>, Failure> {
    let document = checked(text)?.map_err(Failure::Refused)?;
    let environment = document.environments.iter().find(|environment| environment.id.name.as_ref() == "production").ok_or(Failure::Absent)?;
    let placement = placed(&document, environment).map_err(Failure::Refused)?;
    let answered = serde_path_to_error::deserialize::<_, BTreeMap<String, String>>(&mut serde_json::Deserializer::from_str(answer))?;
    let held = answered.into_iter().map(|(name, value)| (name, SecretString::from(value))).collect();
    let within = Subject::Config { project: "tools".into(), config: Name::try_new("production")? };
    Ok(unheld(secrets(&document, environment, &placement), &held, &within).map_or_else(|refusals| refusals.iter().map(ToString::to_string).collect(), |()| BTreeSet::new()))
}

const WITHIN: &str = ", which the config `production` of Doppler's project `tools` does not hold";

const BARE: &str = r#"{"DOPPLER_CONFIG":"production","DOPPLER_ENVIRONMENT":"production","DOPPLER_PROJECT":"tools"}"#;

#[rstest]
#[case::nothing_held(OWNED, BARE, &[
    "`portfolio.stripeKey` names secret `ZIRBANA_STRIPE_KEY`",
    "`machine:web-1` names secret `ZIRBANA_MACHINE_WEB_1_KEY`",
    "the backend names credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
    "the backend names secret `ZIRBANA_ROOT_KEY`",
    "the backend names credential `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`",
])]
#[case::every_one_held(
    OWNED,
    concat!(
        r#"{"B2_APPLICATION_KEY":"K005key","B2_APPLICATION_KEY_ID":"005id","DOPPLER_CONFIG":"production","#,
        r#""TAILSCALE_API_KEY":"tskey-api-x","ZIRBANA_MACHINE_WEB_1_KEY":"-----BEGIN OPENSSH PRIVATE KEY-----","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL","ZIRBANA_STRIPE_KEY":"sk_test_1"}"#
    ),
    &[]
)]
#[case::half_a_set_and_names_not_its_variables(
    OWNED,
    concat!(
        r#"{"B2_APPLICATION_KEY_ID":"005id","MACHINE_WEB_1_KEY":"key","STRIPE_KEY":"sk_test_1","TAILSCALE_API_KEY":"tskey-api-x","#,
        r#""ZIRBANA_MACHINE_WEB-1_KEY":"key","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL","stripeKey":"sk_test_1"}"#
    ),
    &[
        "`portfolio.stripeKey` names secret `ZIRBANA_STRIPE_KEY`",
        "`machine:web-1` names secret `ZIRBANA_MACHINE_WEB_1_KEY`",
        "the backend names credential `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`",
    ]
)]
#[case::every_vendor_with_nothing_held(VENDORS, BARE, &[
    "`zone:example.com` names credential `CLOUDFLARE_API_TOKEN`, or `CLOUDFLARE_API_KEY` with `CLOUDFLARE_EMAIL`, or `CLOUDFLARE_API_USER_SERVICE_KEY`",
    "the backend names credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
    "the backend names secret `ZIRBANA_ROOT_KEY`",
    "the backend names secret `CLOUDFLARE_API_TOKEN`",
    "`machine:web` names credential `DIGITALOCEAN_TOKEN`, or `DIGITALOCEAN_ACCESS_TOKEN`",
    "`environment:production` names credential `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`",
])]
#[case::every_vendor_by_its_second_set(
    VENDORS,
    concat!(
        r#"{"B2_APPLICATION_KEY":"K005key","B2_APPLICATION_KEY_ID":"005id","CLOUDFLARE_API_KEY":"key","CLOUDFLARE_EMAIL":"ops@example.com","#,
        r#""DIGITALOCEAN_ACCESS_TOKEN":"dop_v1_x","#,
        r#""TAILSCALE_OAUTH_CLIENT_ID":"id","TAILSCALE_OAUTH_CLIENT_SECRET":"tskey-client-x","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL"}"#
    ),
    &["the backend names secret `CLOUDFLARE_API_TOKEN`"]
)]
#[case::sets_each_short_of_one(
    VENDORS,
    concat!(
        r#"{"B2_APPLICATION_KEY":"K005key","B2_APPLICATION_KEY_ID":"005id","CLOUDFLARE_EMAIL":"ops@example.com","DIGITALOCEAN_TOKEN":"dop_v1_x","#,
        r#""TAILSCALE_OAUTH_CLIENT_ID":"id","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL"}"#
    ),
    &[
        "`zone:example.com` names credential `CLOUDFLARE_API_TOKEN`, or `CLOUDFLARE_API_KEY` with `CLOUDFLARE_EMAIL`, or `CLOUDFLARE_API_USER_SERVICE_KEY`",
        "the backend names credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
        "the backend names secret `CLOUDFLARE_API_TOKEN`",
    ]
)]
#[case::a_form_an_instance_takes(
    &formed(r#"{ "files": { "bucket": {} } }"#),
    r#"{"B2_APPLICATION_KEY":"K005key","B2_APPLICATION_KEY_ID":"005id","TAILSCALE_API_KEY":"tskey-api-x","ZIRBANA_MACHINE_WEB_KEY":"key","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL"}"#,
    &["`environment:production` names credential `CLOUDFLARE_API_TOKEN`, or `CLOUDFLARE_API_KEY` with `CLOUDFLARE_EMAIL`, or `CLOUDFLARE_API_USER_SERVICE_KEY`"]
)]
#[case::a_form_no_instance_takes(
    &formed("{}"),
    r#"{"B2_APPLICATION_KEY":"K005key","B2_APPLICATION_KEY_ID":"005id","TAILSCALE_API_KEY":"tskey-api-x","ZIRBANA_MACHINE_WEB_KEY":"key","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL"}"#,
    &[]
)]
fn each_secret_an_environment_wants_and_its_store_lacks_is_refused_by_name(#[case] text: &str, #[case] answer: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_eq!(refused(text, answer)?, want.iter().map(|refusal| format!("{refusal}{WITHIN}")).collect(), "{answer}");
    Ok(())
}

#[test]
fn an_environment_that_reads_no_secret_wants_nothing() -> Result<(), Failure> {
    let text = r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production" }] }"#;
    let document = checked(text)?.map_err(Failure::Refused)?;
    let environment = document.environments.first().ok_or(Failure::Absent)?;
    assert!(secrets(&document, environment, &placed(&document, environment).map_err(Failure::Refused)?).is_empty(), "{text}");
    Ok(())
}
