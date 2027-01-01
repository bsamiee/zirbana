use core::iter;

use super::toolchain::Action;
use super::workflow::{Expression, Step};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Login {
    Aws { role: Expression, region: Expression, audience: Option<Expression> },
    GoogleCloud { provider: Expression, service_account: Option<Expression>, audience: Option<Expression> },
    Doppler { identity: Expression, audience: Option<Expression>, variable: Expression },
    OpenBao { address: Expression, mount: Expression, role: Expression, namespace: Option<Expression>, audience: Option<Expression>, variable: Expression },
}

impl From<Login> for Step {
    fn from(login: Login) -> Self {
        const AWS: Action = Action { name: "aws-actions/configure-aws-credentials", version: "v6.3.3", commit: "789683517d297d8e6dae7a179e3ab5483a61a739" };
        const GOOGLE: Action = Action { name: "google-github-actions/auth", version: "v3.1.0", commit: "9f7340860df7cdfaba9f643d21e26ff0024a5e77" };
        const DOPPLER: Store = Store { name: "Doppler", request: "https://api.doppler.com/v3/auth/oidc", body: "{identity: $ENV.IDENTITY, token: .}", token: ".token" };
        const OPENBAO: Store = Store {
            name: "OpenBao",
            request: r#"${NAMESPACE:+-H "X-Vault-Namespace: $NAMESPACE"} "${SERVER%/}/v1/auth/$MOUNT/login""#,
            body: "{role: $ENV.IDENTITY, jwt: .}",
            token: ".auth.client_token",
        };
        match login {
            Login::Aws { role, region, audience } => {
                let audience = audience.into_iter().chain([Expression::literal("sts.amazonaws.com")]).reduce(|preferred, usual| preferred | usual);
                let session = "github-run-${{ github.run_id }}".to_owned();
                let inputs = [("role-to-assume", role.embedded()), ("aws-region", region.embedded()), ("audience", embedded(audience)), ("role-session-name", session)];
                Self { condition: Some(role.is_set()), ..AWS.step("Sign in to AWS", inputs) }
            }
            Login::GoogleCloud { provider, service_account, audience } => {
                let inputs = [("workload_identity_provider", provider.embedded()), ("service_account", embedded(service_account)), ("audience", embedded(audience))];
                Self { condition: Some(provider.is_set()), ..GOOGLE.step("Sign in to Google Cloud", inputs) }
            }
            Login::Doppler { identity, audience, variable } => DOPPLER.step(&identity, audience, &variable, []),
            Login::OpenBao { address, mount, role, namespace, audience, variable } =>
                OPENBAO.step(&role, audience, &variable, [("SERVER", address.embedded()), ("MOUNT", mount.embedded()), ("NAMESPACE", embedded(namespace))]),
        }
    }
}

struct Store {
    name: &'static str,
    request: &'static str,
    body: &'static str,
    token: &'static str,
}

impl Store {
    fn step<const SETTINGS: usize>(self, identity: &Expression, audience: Option<Expression>, variable: &Expression, settings: [(&str, String); SETTINGS]) -> Step {
        let Self { name, request, body, token } = self;
        let script = format!(
            r#"request=$(printf 'Authorization: Bearer %s\n' "$ACTIONS_ID_TOKEN_REQUEST_TOKEN" |
  curl -fsS --retry 3 -G -H @- ${{AUDIENCE:+--data-urlencode "audience=$AUDIENCE"}} "$ACTIONS_ID_TOKEN_REQUEST_URL" |
  jq -ce '.value // error("GitHub issued no identity token") | {body}')
token=$(printf '%s' "$request" | curl -fsS -H 'Content-Type: application/json' --data-binary @- {request} | jq -er '{token}')
printf '::add-mask::%s\n' "$token"
printf '%s=%s\n' "$TOKEN_VARIABLE" "$token" >>"$GITHUB_ENV""#
        );
        let env = iter::chain(settings, [("IDENTITY", identity.embedded()), ("AUDIENCE", embedded(audience)), ("TOKEN_VARIABLE", variable.embedded())]);
        Step { name: Some(format!("Sign in to {name}")), condition: Some(identity.is_set()), env: env.map(|(name, value)| (name.to_owned(), value)).collect(), ..Step::run(script) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn embedded(value: Option<Expression>) -> String { value.map_or_default(|value| value.embedded()) }
