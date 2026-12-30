use core::fmt::{self, Display};
use std::collections::BTreeSet;
use std::ffi::OsString;

use itertools::{Either, Itertools};
use similar::{Algorithm, DiffOp, capture_diff_slices};
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Difference {
    pub missing: Vec<String>,
    pub foreign: Vec<String>,
}

impl Difference {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.missing.is_empty() && self.foreign.is_empty() }
}

impl Display for Difference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sides = [("Missing", &self.missing), ("Foreign", &self.foreign)].into_iter().filter(|(_, rules)| !rules.is_empty());
        sides.format_with(". ", |(side, rules), write| write(&format_args!("{side}: {}", rules.iter().format_with(", ", |rule, write| write(&format_args!("`{rule}`")))))).fmt(out)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn declared_rules(root: &Machine, text: &str) -> Result<Vec<String>, MachineError> {
    const LOAD: &str = "nft --file - && exec nft --stateless list ruleset";
    let alone = ["unshare", "--net"].into_iter().map(OsString::from).chain(shell(LOAD));
    rules(root, root.open(alone).await?.success(text.as_bytes()).await?)
}

pub(crate) async fn live_rules(root: &Machine, ids: &BTreeSet<String>) -> Result<Vec<String>, MachineError> {
    const LIST: &str = r#"
        command -v nft >/dev/null || exit 0
        tables=$(nft list tables) || exit
        for table do
            case "
$tables
" in *"
table $table
"*) nft --stateless list table ${table%% *} "${table#* }" || exit;; esac
        done"#;
    rules(root, root.exec(shell(LIST).args(ids)).await?)
}

fn rules(root: &Machine, listing: Vec<u8>) -> Result<Vec<String>, MachineError> {
    let listing = String::from_utf8(listing).map_err(|source| root.malformed("list of nftables rules", Some(source.into())))?;
    let lines = listing.lines().map(str::trim).filter(|line| !line.is_empty()).scan(Vec::new(), |blocks, line| {
        let rule = (line != "}").then(|| blocks.iter().copied().chain([line.trim_end_matches(" {")]).join(": "));
        match &rule {
            Some(_) => blocks.extend(line.strip_suffix(" {")),
            None => drop(blocks.pop()),
        }
        Some(rule)
    });
    Ok(lines.flatten().sorted_by(|left, right| table(left).cmp(table(right))).collect())
}

fn table(rule: &str) -> &str { rule.split_once(": ").map_or(rule, |(table, _)| table) }

pub(crate) fn compare(declared: &[String], live: &[String]) -> (Difference, BTreeSet<String>) {
    let changes = capture_diff_slices(Algorithm::Myers, declared, live);
    let changes = changes.iter().filter(|change| !matches!(change, DiffOp::Equal { .. }));
    let missing = changes.clone().flat_map(|change| declared.get(change.old_range()).unwrap_or_default()).cloned().collect();
    let (admitted, foreign) = changes.flat_map(|change| live.get(change.new_range()).unwrap_or_default()).partition_map(|rule| match admitted_interface(rule) {
        Some(interface) => Either::Left(interface.to_owned()),
        None => Either::Right(rule.clone()),
    });
    (Difference { missing, foreign }, admitted)
}

fn admitted_interface(rule: &str) -> Option<&str> {
    let (_, rule) = rule.rsplit_once(": ")?;
    let condition = rule.strip_suffix(" counter accept")?;
    let interface = condition.strip_prefix("iifname ").or_else(|| condition.strip_prefix("oifname ")?.strip_suffix(" ct state established,related"))?;
    interface.strip_prefix('"')?.strip_suffix('"').filter(|name| !name.contains('"'))
}
