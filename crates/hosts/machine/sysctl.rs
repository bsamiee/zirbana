use std::collections::BTreeMap;
use std::path::Path;

use ipnet::IpNet;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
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
    const READ: &str = r#"for key; do value=$(sysctl -n "$key") || exit $?; printf '%s\0' "$value"; done"#;
    profile(machine, settings)?;
    let reply = machine.exec(shell(READ, settings.keys()), &[], Privilege::User).await?;
    let read = machine.records("kernel settings", &reply)?;
    Ok(read.iter().eq_by(settings.values(), |[actual], expected| actual.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()).eq(expected.split_ascii_whitespace().map(str::as_bytes))))
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const APPLY: &str = r#"exec sysctl -w "$@""#;
    let named = !owner.starts_with('.') && !owner.is_empty() && owner.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
    named.ok_or_else(|| machine.failed(format!("use `{owner}` as a sysctl profile name"), None))?;
    let (file, body) = (format!("/etc/sysctl.d/{owner}.conf"), profile(machine, settings)?);
    let stored = machine.read(Path::new(&file), Privilege::Root).await?;
    if body.is_empty() {
        machine.remove(Path::new(&file), Privilege::Root).await?;
        return Ok(stored.is_some());
    }
    let (active, persisted) = (matches(machine, settings).await?, stored.as_deref() == Some(body.as_bytes()));
    if !active {
        let assignments = settings.iter().map(|(key, value)| format!("{key}={value}"));
        let applied = machine.run(shell(APPLY, assignments), &[], Privilege::Root).await;
        match matches(machine, settings).await {
            Ok(true) => (),
            observed => {
                machine.require_success(applied?, || format!("apply kernel settings in `{file}`"))?;
                observed?.ok_or_else(|| machine.failed(format!("observe requested kernel settings from `{file}`"), None))?;
            }
        }
    }
    if !persisted {
        machine.write(Path::new(&file), body.as_bytes(), 0o644, Privilege::Root).await?;
    }
    Ok(!active || !persisted)
}

fn profile(machine: &Machine, settings: &BTreeMap<&str, String>) -> Result<String, MachineError> {
    let lines = settings.iter().map(|(key, value)| {
        let valid = !key.starts_with('-')
            && key.split(['.', '/']).all(|segment| !segment.is_empty() && segment != ".." && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
            && !value.contains(['\0', '\r', '\n', '#', ';']);
        valid.then(|| format!("{key} = {value}\n")).ok_or_else(|| machine.failed(format!("encode kernel setting `{key}`"), None))
    });
    lines.collect()
}
