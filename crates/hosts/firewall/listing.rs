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
    pub admitted: BTreeSet<String>,
}

impl Difference {
    pub(crate) fn between(declared: &[String], live: &[String]) -> Self {
        let changes = capture_diff_slices(Algorithm::Myers, declared, live);
        let changes = changes.iter().filter(|change| !matches!(change, DiffOp::Equal { .. }));
        let missing = changes.clone().flat_map(|change| declared.get(change.old_range()).unwrap_or_default()).cloned().collect();
        let (admitted, foreign) = changes.flat_map(|change| live.get(change.new_range()).unwrap_or_default()).partition_map(|rule| match admitted_interface(rule) {
            Some(interface) => Either::Left(interface.to_owned()),
            None => Either::Right(rule.clone()),
        });
        Self { missing, foreign, admitted }
    }

    pub const fn is_empty(&self) -> bool { self.missing.is_empty() && self.foreign.is_empty() }
}

impl Display for Difference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sides = [("Missing", &self.missing), ("Foreign", &self.foreign)].into_iter().filter(|(_, rules)| !rules.is_empty());
        sides.format_with(". ", |(side, rules), write| write(&format_args!("{side}: {}", rules.iter().format_with(", ", |rule, write| write(&format_args!("`{rule}`")))))).fmt(out)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn listed(root: &Machine, tables: &BTreeSet<String>, declared: Option<&str>) -> Result<Vec<String>, MachineError> {
    const LOAD: &str = r#"nft --file - && exec "$@""#;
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
    let alone = declared.into_iter().flat_map(|_| ["unshare", "--net"].map(OsString::from).into_iter().chain(shell(LOAD)));
    let listing = root.open(alone.chain(shell(LIST).args(tables))).await?.success(declared.unwrap_or_default().as_bytes()).await?;
    let listing = String::from_utf8_lossy(&listing);
    let lines = listing.lines().map(str::trim).filter(|line| !line.is_empty()).scan(Vec::new(), |blocks, line| {
        let rule = (line != "}").then(|| blocks.iter().copied().chain([line.trim_end_matches(" {")]).join(": "));
        match &rule {
            Some(_) => blocks.extend(line.strip_suffix(" {")),
            None => drop(blocks.pop()),
        }
        Some(rule)
    });
    Ok(lines.flatten().collect())
}

fn admitted_interface(rule: &str) -> Option<&str> {
    let (_, rule) = rule.rsplit_once(": ")?;
    let condition = rule.strip_suffix(" counter accept")?;
    let interface = condition.strip_prefix("iifname ").or_else(|| condition.strip_prefix("oifname ")?.strip_suffix(" ct state established,related"))?;
    interface.strip_prefix('"')?.strip_suffix('"').filter(|name| !name.contains('"'))
}
