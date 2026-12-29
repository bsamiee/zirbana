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
        let optional = |value: Option<Expression>| value.as_ref().map_or_default(Expression::embedded);
        match login {
            Login::Aws { role, region, audience } => {
                let issuer = Expression::literal("sts.amazonaws.com");
                let inputs = [
                    ("role-to-assume", role.embedded()),
                    ("aws-region", region.embedded()),
                    ("audience", audience.map_or(issuer.clone(), |audience| audience.or(&issuer)).embedded()),
                    ("role-session-name", "github-run-${{ github.run_id }}".to_owned()),
                ];
                let action = Self::uses("aws-actions/configure-aws-credentials@789683517d297d8e6dae7a179e3ab5483a61a739", inputs);
                Self { name: Some("Sign in to AWS".to_owned()), condition: Some(role.is_set()), ..action }
            }
            Login::GoogleCloud { provider, service_account, audience } => {
                let inputs = [("workload_identity_provider", provider.embedded()), ("service_account", optional(service_account)), ("audience", optional(audience))];
                let action = Self::uses("google-github-actions/auth@9f7340860df7cdfaba9f643d21e26ff0024a5e77", inputs);
                Self { name: Some("Sign in to Google Cloud".to_owned()), condition: Some(provider.is_set()), ..action }
            }
            Login::Doppler { identity, audience, variable } => {
                let endpoint = [("SERVER", "https://api.doppler.com".to_owned()), ("ROUTE", "v3/auth/oidc".to_owned())];
                exchange("Doppler", (&identity, optional(audience), &variable), ["identity", "token", "token"], endpoint)
            }
            Login::OpenBao { address, mount, role, namespace, audience, variable } => {
                let endpoint = [("SERVER", address.embedded()), ("ROUTE", format!("v1/auth/{}/login", mount.embedded())), ("NAMESPACE", optional(namespace))];
                exchange("OpenBao", (&role, optional(audience), &variable), ["role", "jwt", "auth.client_token"], endpoint)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn exchange(
    store: &str,
    (identity, audience, variable): (&Expression, String, &Expression),
    [identity_field, assertion_field, token_path]: [&str; 3],
    endpoint: impl IntoIterator<Item = (&'static str, String)>,
) -> Step {
    let env = [
        ("IDENTITY", identity.embedded()),
        ("AUDIENCE", audience),
        ("TOKEN_VARIABLE", variable.embedded()),
        ("IDENTITY_FIELD", identity_field.to_owned()),
        ("ASSERTION_FIELD", assertion_field.to_owned()),
        ("TOKEN_PATH", token_path.to_owned()),
    ];
    Step {
        name: Some(format!("Sign in to {store}")),
        condition: Some(identity.is_set()),
        env: env.into_iter().chain(endpoint).map(|(name, value)| (name.to_owned(), value)).collect(),
        ..Step::run(EXCHANGE.to_owned())
    }
}
