use super::workflow::{Expression, Step};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display("{name} {version}")]
pub(super) struct Action {
    pub name: &'static str,
    pub version: &'static str,
    pub commit: &'static str,
}

impl Action {
    pub(super) fn step<'input>(self, purpose: &str, inputs: impl IntoIterator<Item = (&'input str, String)>) -> Step {
        Step { name: Some(format!("{purpose} with {self}")), ..Step::uses(&format!("{}@{}", self.name, self.commit), inputs) }
    }
}

#[derive(Debug, Clone)]
pub enum Toolchain {
    Node { version: Expression },
    Bun { version: Expression },
    Uv { version: Expression },
    DotNet { version: Expression },
    Rust { channel: String },
}

impl Toolchain {
    pub fn steps(self) -> Vec<Step> {
        const NODE: Action = Action { name: "actions/setup-node", version: "v7.2.0", commit: "8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce" };
        const BUN: Action = Action { name: "oven-sh/setup-bun", version: "v2.2.0", commit: "0c5077e51419868618aeaa5fe8019c62421857d6" };
        const UV: Action = Action { name: "astral-sh/setup-uv", version: "v10.4.2", commit: "36300bab3f61b84e19f32b6bd26b7897f3c7e951" };
        const DOTNET: Action = Action { name: "actions/setup-dotnet", version: "v6.1.0", commit: "0f4a354dd5547a28c70b7853dbd95d5b67886e73" };
        let named = |name: &str, script: String| Step { name: Some(name.to_owned()), ..Step::run(script) };
        match self {
            Self::Node { version } => vec![
                NODE.step("Install Node", [("node-version", version.embedded()), ("package-manager-cache", "false".to_owned())]),
                named("Install Corepack", "npm install --global corepack\ncorepack enable".to_owned()),
            ],
            Self::Bun { version } => vec![BUN.step("Install Bun", [("bun-version", version.embedded())])],
            Self::Uv { version } => vec![UV.step("Install uv", [("version", version.embedded()), ("enable-cache", "false".to_owned())])],
            Self::DotNet { version } => vec![DOTNET.step("Install .NET", [("dotnet-version", version.embedded())])],
            Self::Rust { channel } => {
                let script = format!(
                    r#"export PATH="$HOME/.cargo/bin:$PATH"
type -P rustup >/dev/null || curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
rustup toolchain install {channel} --profile minimal
printf '%s\n' "$HOME/.cargo/bin" >>"$GITHUB_PATH""#
                );
                vec![named("Install Rust", script)]
            }
        }
    }
}
