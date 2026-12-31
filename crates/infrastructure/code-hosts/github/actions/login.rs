use super::toolchain::Action;
use super::workflow::{Expression, Step};

// --- [VALUES] --------------------------------------------------------------------------

const EXCHANGE: &str = r#"request=$(printf 'Authorization: Bearer %s\n' "$ACTIONS_ID_TOKEN_REQUEST_TOKEN" |
  curl -fsS --retry 3 -G -H @- ${AUDIENCE:+--data-urlencode "audience=$AUDIENCE"} "$ACTIONS_ID_TOKEN_REQUEST_URL" |
  jq -ce '{($ENV.IDENTITY_FIELD): $ENV.IDENTITY, ($ENV.ASSERTION_FIELD): (.value // error("GitHub issued no identity token"))}')
token=$(printf '%s' "$request" |
  curl -fsS -H 'Content-Type: application/json' ${NAMESPACE:+-H "X-Vault-Namespace: $NAMESPACE"} --data-binary @- "${SERVER%/}/$ROUTE" |
  jq -er 'getpath($ENV.TOKEN_PATH / ".")')
printf '::add-mask::%s\n' "$token"
printf '%s=%s\n' "$TOKEN_VARIABLE" "$token" >>"$GITHUB_ENV""#;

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
        match login {
            Login::Aws { role, region, audience } => {
                let issuer = Expression::literal("sts.amazonaws.com");
                let audience = match audience {
                    Some(audience) => audience | issuer,
                    None => issuer,
                };
                let inputs =
                    [("role-to-assume", role.embedded()), ("aws-region", region.embedded()), ("audience", audience.embedded()), ("role-session-name", "github-run-${{ github.run_id }}".to_owned())];
                Self { condition: Some(role.is_set()), ..AWS.step("Sign in to AWS", inputs) }
            }
            Login::GoogleCloud { provider, service_account, audience } => {
                let inputs = [("workload_identity_provider", provider.embedded()), ("service_account", embedded(service_account.as_ref())), ("audience", embedded(audience.as_ref()))];
                Self { condition: Some(provider.is_set()), ..GOOGLE.step("Sign in to Google Cloud", inputs) }
            }
            Login::Doppler { identity, audience, variable } => Exchange {
                store: "Doppler",
                server: "https://api.doppler.com".to_owned(),
                route: "v3/auth/oidc".to_owned(),
                identity: ("identity", identity),
                assertion: "token",
                audience,
                token: "token",
                variable,
                ..
            }
            .into(),
            Login::OpenBao { address, mount, role, namespace, audience, variable } => Exchange {
                store: "OpenBao",
                server: address.embedded(),
                route: format!("v1/auth/{}/login", mount.embedded()),
                namespace,
                identity: ("role", role),
                assertion: "jwt",
                audience,
                token: "auth.client_token",
                variable,
            }
            .into(),
        }
    }
}

struct Exchange {
    store: &'static str,
    server: String,
    route: String,
    namespace: Option<Expression> = None,
    identity: (&'static str, Expression),
    assertion: &'static str,
    audience: Option<Expression>,
    token: &'static str,
    variable: Expression,
}

impl From<Exchange> for Step {
    fn from(Exchange { store, server, route, namespace, identity: (field, identity), assertion, audience, token, variable }: Exchange) -> Self {
        let env = [
            ("SERVER", server),
            ("ROUTE", route),
            ("NAMESPACE", embedded(namespace.as_ref())),
            ("IDENTITY", identity.embedded()),
            ("IDENTITY_FIELD", field.to_owned()),
            ("ASSERTION_FIELD", assertion.to_owned()),
            ("AUDIENCE", embedded(audience.as_ref())),
            ("TOKEN_PATH", token.to_owned()),
            ("TOKEN_VARIABLE", variable.embedded()),
        ];
        Self { name: Some(format!("Sign in to {store}")), condition: Some(identity.is_set()), env: env.map(|(name, value)| (name.to_owned(), value)).into(), ..Self::run(EXCHANGE.to_owned()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn embedded(value: Option<&Expression>) -> String { value.map_or_default(Expression::embedded) }
