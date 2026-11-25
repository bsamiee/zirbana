//! The secret store a named environment reads: each value its plan wants by name, and a refusal of each the store's answer lacks.
//!
//! Written from decisions 191, 192, and 351 of `DESIGN.md` section 16, `SHAPE.md` sections 03.1 and 03.6, gaps 04.2 01 to 04 of
//! `research/phase-07-plan.md`, and the credential variables each vendor's provider reads at the release `research/environment.md` section 05.1
//! names, read again in source on 2026-11-25 (DigitalOcean's at `terraform-provider-digitalocean@v2.109.0:digitalocean/provider.go:54-56`). The
//! interface these tests call, with no answer fetched and no variable read:
//! - `zirbana_resolver::secrets(document, environment, placement)`: each secret of the backend's store the environment reads, with the first
//!   thing that reads it
//! - `zirbana_planner::secrets::unheld(wanted, held, within)`: every refusal of a wanted secret the store's answer `held` lacks, as
//!   `Unresolved` naming its reader, the secret, and the store's config `within`
//!
//! What a named environment wants of its store:
//! - Each `secret()` setting of each app with a process it runs, as `ZIRBANA_<SETTING>`, upper case with an underscore at each word boundary
//! - The key of each machine it owns, `ZIRBANA_MACHINE_<NAME>_KEY` in the same case (gap 04.2 03)
//! - The root key of stored state, `ZIRBANA_ROOT_KEY`, and the credential of the backend's object storage form, where the environment holds
//!   machines (gap 04.2 03, decision 620)
//! - The credential of the backend's tailnet, of each zone it answers under, and of each vendor whose value the environment holds, or whose form an
//!   instance takes, under any one complete set of the variables its provider reads (decision 192), named by the first thing holding that value
//!
//! Each answer `held` is the body Doppler's secrets download gave a config on 2026-11-25, which holds `DOPPLER_CONFIG`, `DOPPLER_ENVIRONMENT`,
//! and `DOPPLER_PROJECT` beside the config's own secrets.

use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use rstest::rstest;
use secrecy::SecretString;
use zirbana_planner::secrets::unheld;
use zirbana_resolver::{placed, secrets};
use zirbana_types::{Name, Refusal, Subject};

use crate::document::checked;

/// What fails a case before its assertions run.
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

/// A backend of owned machines on its tailnet, its secrets at Doppler and its state on B2, and one app reading a secret and a plain setting.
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

/// A backend of every vendor: the tailnet, a store on R2, a Cloudflare zone, a rented machine of DigitalOcean, a backup bucket on B2, and an app
/// reading a secret that the environment does not run.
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

/// An owned machine whose environment states R2 as the form of object storage, with an app that requests a bucket or none.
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

/// Every refusal of what the environment `production` of a document wants against Doppler's answer, as each prints, or none.
fn refused(text: &str, answer: &str) -> Result<BTreeSet<String>, Failure> {
    let document = checked(text)?.map_err(Failure::Refused)?;
    let environment = document.environments.iter().find(|environment| environment.id.name.as_ref() == "production").ok_or(Failure::Absent)?;
    let placement = placed(&document, environment).map_err(Failure::Refused)?;
    let answered = serde_path_to_error::deserialize::<_, BTreeMap<String, String>>(&mut serde_json::Deserializer::from_str(answer))?;
    let held = answered.into_iter().map(|(name, value)| (name, SecretString::from(value))).collect();
    let within = Subject::Config { project: "tools".into(), config: Name::try_new("production")? };
    Ok(unheld(secrets(&document, environment, &placement), &held, &within).map_or_else(|refusals| refusals.iter().map(ToString::to_string).collect(), |()| BTreeSet::new()))
}

/// How each refusal of this file ends: the store a named environment `production` of the project `tools` reads.
const WITHIN: &str = ", which the config `production` of Doppler's project `tools` does not hold";

/// What the config `production` of `tools` is where its writer set none of its own secrets.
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
// Half of B2's one set is no credential, and a value under its setting's own key or under the machine's name as written is no secret it reads.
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
// A rented machine holds no key of the store, Cloudflare's credential is named once by the zone, which comes before the store, a store on R2
// names Cloudflare's API token, the one set its S3 key derives from (slice S1), the repository needs no credential, since no field names it
// (decision 620), and the secret of an app the environment does not run is wanted by none.
#[case::every_vendor_with_nothing_held(VENDORS, BARE, &[
    "`zone:example.com` names credential `CLOUDFLARE_API_TOKEN`, or `CLOUDFLARE_API_KEY` with `CLOUDFLARE_EMAIL`, or `CLOUDFLARE_API_USER_SERVICE_KEY`",
    "the backend names credential `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`",
    "the backend names secret `ZIRBANA_ROOT_KEY`",
    "the backend names secret `CLOUDFLARE_API_TOKEN`",
    "`machine:web` names credential `DIGITALOCEAN_TOKEN`, or `DIGITALOCEAN_ACCESS_TOKEN`",
    "`environment:production` names credential `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`",
])]
// Decision 192: any one complete set serves, the second of each vendor here, but the store on R2, whose S3 key Cloudflare derives from an API
// token alone.
#[case::every_vendor_by_its_second_set(
    VENDORS,
    concat!(
        r#"{"B2_APPLICATION_KEY":"K005key","B2_APPLICATION_KEY_ID":"005id","CLOUDFLARE_API_KEY":"key","CLOUDFLARE_EMAIL":"ops@example.com","#,
        r#""DIGITALOCEAN_ACCESS_TOKEN":"dop_v1_x","#,
        r#""TAILSCALE_OAUTH_CLIENT_ID":"id","TAILSCALE_OAUTH_CLIENT_SECRET":"tskey-client-x","ZIRBANA_ROOT_KEY":"AGE-SECRET-KEY-1TRIAL"}"#
    ),
    &["the backend names secret `CLOUDFLARE_API_TOKEN`"]
)]
// Of a set, every variable: Cloudflare's email without its key, and a Tailscale client with no secret, serve no credential.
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
// A vendor's form an instance takes wants its credential, named by its environment, and a form no request takes wants nothing.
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

/// An environment that reads no secret wants nothing of a store, so a plan of it reads none: no machine, no vendor's value, and no app.
#[test]
fn an_environment_that_reads_no_secret_wants_nothing() -> Result<(), Failure> {
    let text = r#"{ "schema": "<version>", "backend": "tools", "environments": [{ "id": "environment:production" }] }"#;
    let document = checked(text)?.map_err(Failure::Refused)?;
    let environment = document.environments.first().ok_or(Failure::Absent)?;
    assert!(secrets(&document, environment, &placed(&document, environment).map_err(Failure::Refused)?).is_empty(), "{text}");
    Ok(())
}
