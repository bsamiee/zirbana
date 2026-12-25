use core::iter;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use ipnet::IpNet;
use itertools::Itertools;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::{Content, Placement};
use crate::machine::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn forwarding_key(prefix: IpNet) -> &'static str {
    match prefix {
        IpNet::V4(_) => "net.ipv4.ip_forward",
        IpNet::V6(_) => "net.ipv6.conf.all.forwarding",
    }
}

pub async fn matches(machine: &Machine, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    Ok(values(machine, settings).await?.iter().eq_by(settings.values(), |held, stated| agrees(stated, held)))
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const WRITE: &str = r#"
        while test "$#" -gt 0; do
            printf '%s\n' "$2" > "$1" || { printf '%s does not take `%s`\n' "$1" "$2" >&2; exit 1; }
            shift 2
        done"#;
    let is_file_name = !owner.starts_with('.') && Path::new(owner).file_name() == Some(owner.as_ref());
    is_file_name.ok_or_else(|| machine.failed(format!("use `{owner}` as a sysctl profile name"), None))?;
    let path = Path::new("/etc/sysctl.d").join(format!("{owner}.conf"));
    let lines = settings.iter().map(|(key, value)| (!value.contains('\n')).then(|| format!("{key} = {value}\n")).ok_or_else(|| machine.failed(format!("keep `{key}` on one line"), None)));
    let lines = lines.collect::<Result<String, _>>()?;
    let profile = (!settings.is_empty()).then(|| lines.into_bytes());
    let before = values(machine, settings).await?;
    let is_kept = machine.read(&path, Privilege::Root).await? == profile;
    if !is_kept {
        let content = profile.map_or(Content::Absent, |bytes| Content::File { bytes, mode: 0o644 });
        machine.place(vec![Placement { path: path.clone(), content }], Privilege::Root).await?;
    }
    let after = if before.iter().eq_by(settings.values(), |held, stated| agrees(stated, held)) {
        before.clone()
    } else {
        let assignments = settings.iter().map(|(key, value)| Ok([live(machine, key)?.into_os_string(), value.into()])).collect::<Result<Vec<_>, MachineError>>()?;
        machine.exec(shell(WRITE, assignments.into_iter().flatten()), &[], Privilege::Root).await?;
        values(machine, settings).await?
    };
    let refused = iter::zip(settings, &after).find(|((_, stated), held)| !agrees(stated, held) && numbers(stated).and(numbers(held)).is_some());
    refused.map_or(Ok(!is_kept || before != after), |((key, stated), held)| Err(machine.failed(format!("hold `{key} = {stated}`, the kernel keeps `{held}`"), None)))
}

async fn values(machine: &Machine, settings: &BTreeMap<&str, String>) -> Result<Vec<String>, MachineError> {
    const READ: &str = r#"for path do cat -- "$path" && printf '\0' || exit; done"#;
    let paths = settings.keys().map(|key| live(machine, key)).collect::<Result<Vec<_>, _>>()?;
    let reply = machine.exec(shell(READ, paths), &[], Privilege::User).await?;
    Ok(machine.records("kernel settings", &reply)?.into_iter().map(|[held]| String::from_utf8_lossy(held).split_ascii_whitespace().join(" ")).collect())
}

fn agrees(stated: &str, held: &str) -> bool {
    match (numbers(stated), numbers(held)) {
        (Some(stated), Some(held)) => held.starts_with(&stated),
        _ => stated.split_ascii_whitespace().eq(held.split_ascii_whitespace()),
    }
}

fn numbers(text: &str) -> Option<Vec<i128>> {
    let number = |word: &str| {
        let digits = word.strip_prefix('-').unwrap_or(word);
        let hexadecimal = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")).map(|digits| (digits, 16));
        let octal = digits.strip_prefix('0').filter(|digits| !digits.is_empty()).map(|digits| (digits, 8));
        let (digits, radix) = hexadecimal.or(octal).unwrap_or((digits, 10));
        i128::from_str_radix(digits, radix).ok().map(|value| if word.starts_with('-') { -value } else { value })
    };
    text.split_ascii_whitespace().map(number).collect::<Option<Vec<_>>>().filter(|numbers| !numbers.is_empty())
}

fn live(machine: &Machine, key: &str) -> Result<PathBuf, MachineError> {
    let is_dotted = key.chars().find(|&separator| matches!(separator, '.' | '/')) == Some('.');
    let relative = key.chars().map(|character| match character {
        '.' if is_dotted => '/',
        '/' if is_dotted => '.',
        kept => kept,
    });
    let relative = PathBuf::from(relative.collect::<String>());
    let is_setting = relative.components().all(|part| matches!(part, Component::Normal(_)));
    is_setting.then(|| Path::new("/proc/sys").join(relative)).ok_or_else(|| machine.failed(format!("use `{key}` as a kernel setting"), None))
}
