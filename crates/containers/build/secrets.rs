use core::{iter, mem};
use std::collections::BTreeMap;
use std::sync::LazyLock;

use aho_corasick::{AhoCorasick, MatchKind};
use itertools::Itertools;
use regex::bytes::Regex;
use secrecy::{ExposeSecret, SecretSlice};

use crate::variables::{VariableError, VariableName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct Secrets(BTreeMap<VariableName, SecretSlice<u8>>);

impl Secrets {
    pub(crate) fn select<'name>(names: impl IntoIterator<Item = &'name VariableName>, values: &BTreeMap<VariableName, SecretSlice<u8>>) -> Result<Self, VariableError> {
        let selected = names.into_iter().map(|name| Ok((name.clone(), values.get(name).cloned().ok_or_else(|| VariableError::Unset { name: name.clone() })?)));
        selected.collect::<Result<_, _>>().map(Self)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&SecretSlice<u8>> { self.0.get(name) }

    pub(crate) fn variables<'name>(&self, names: impl IntoIterator<Item = &'name VariableName>) -> Result<BTreeMap<&'name VariableName, &str>, VariableError> {
        let values = names.into_iter().filter_map(|name| Some((name, self.0.get(name)?.expose_secret())));
        values.map(|(name, value)| str::from_utf8(value).map(|text| (name, text)).map_err(|source| VariableError::Encoding { name: name.clone(), source })).collect()
    }

    pub(crate) fn mask(&self) -> Mask { Mask::new(self.0.iter().flat_map(|(name, value)| iter::chain([value.expose_secret()], nuget_credential(name, value.expose_secret())))) }
}

pub(crate) struct Mask {
    values: Vec<Vec<u8>>,
    matcher: AhoCorasick,
}

impl Mask {
    #[expect(clippy::expect_used, reason = "The secrets of one build stay far below the 2 billion states of an automaton")]
    fn new<'secret>(secrets: impl Iterator<Item = &'secret [u8]>) -> Self {
        let values = secrets.flat_map(|value| [value, value.trim_ascii()]).filter(|value| !value.is_empty()).unique().map(<[u8]>::to_vec).collect::<Vec<_>>();
        let matcher = AhoCorasick::builder().match_kind(MatchKind::LeftmostLongest).build(&values).expect("automaton over the secrets of a build");
        Self { values, matcher }
    }

    pub(crate) fn bytes(&self, printed: &[u8]) -> Vec<u8> {
        let mut shown = Vec::with_capacity(printed.len());
        self.matcher.replace_all_with_bytes(printed, &mut shown, |_, _, shown| {
            shown.extend_from_slice(b"[secret]");
            true
        });
        shown
    }

    pub(crate) fn text(&self, printed: &str) -> String { String::from_utf8_lossy_owned(self.bytes(printed.as_bytes())) }

    pub(crate) fn chunk(&self, unprinted: &mut Vec<u8>) -> Vec<u8> {
        let undecided = unprinted.split_off(self.decided(unprinted));
        self.bytes(&mem::replace(unprinted, undecided))
    }

    fn decided(&self, printed: &[u8]) -> usize {
        let longest = self.values.iter().map(Vec::len).max().unwrap_or_default();
        let secrets = self.matcher.find_iter(printed).map(|secret| secret.range()).collect::<Vec<_>>();
        let may_continue = |&start: &usize| {
            let (_, rest) = printed.split_at(start);
            !secrets.iter().any(|secret| secret.start < start && start < secret.end) && self.values.iter().any(|value| value.len() > rest.len() && value.starts_with(rest))
        };
        (printed.len().saturating_sub(longest)..printed.len()).find(may_continue).unwrap_or(printed.len())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn nuget_credential<'secret>(name: &VariableName, value: &'secret [u8]) -> impl Iterator<Item = &'secret [u8]> {
    #[expect(clippy::expect_used, reason = "The pattern is fixed")]
    static NUGET_CREDENTIAL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is-u)^\s*Username=(.*?);\s*Password=(.*?)(?:;ValidAuthenticationTypes=.*)?\s*$").expect("pattern of a NuGet credential"));
    let named = AsRef::<str>::as_ref(name).starts_with("NuGetPackageSourceCredentials_").then(|| NUGET_CREDENTIAL.captures(value)).flatten();
    named.into_iter().flat_map(|credential| credential.extract::<2>().1)
}
