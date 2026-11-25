//! GitHub: the repository the definition sits in.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::serde_as;
use zirbana_types::Word;

/// Each set of variables GitHub's provider reads its credential from, either one serving: a token, or an app's id, installation, and key
/// (`terraform-provider-github@v6.13.0`, `github/provider.go:61-90`).
pub const CREDENTIAL: &[&[&str]] = &[&["GITHUB_TOKEN"], &["GITHUB_APP_ID", "GITHUB_APP_INSTALLATION_ID", "GITHUB_APP_PEM_FILE"]];

/// The repository the definition sits in, named by its remote, which the engine imports and never creates, each setting left out leaving
/// GitHub's live value (decision 189).
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "GithubRepository")]
pub struct Repository {
    /// Who can see it.
    #[serde_as(deserialize_as = "Option<Word<Visibility>>")]
    pub visibility: Option<Visibility>,
    /// The one method a pull request merges by.
    #[serde_as(deserialize_as = "Option<Word<Merge>>")]
    pub merge: Option<Merge>,
}

/// Who can see a repository, in GitHub's words.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(rename = "GithubVisibility")]
pub enum Visibility {
    Public,
    Private,
    Internal,
}

/// How a pull request merges, in GitHub's words.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(rename = "GithubMerge")]
pub enum Merge {
    #[expect(clippy::enum_variant_names, reason = "GitHub names a merge commit's method `merge`, beside `squash` and `rebase` (decision 189)")]
    Merge,
    Squash,
    Rebase,
}
