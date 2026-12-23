use std::collections::BTreeMap;
use std::path::Path;

use ipnet::IpNet;

use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::files::WriteOptions;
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
    const READ: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        for key; do
            value=$(sysctl -n "$key") || exit $?
            printf '%s\0' "$value"
        done
    "#;
    if settings.is_empty() {
        return Ok(true);
    }
    settings.keys().try_for_each(|key| valid_key(key).ok_or_else(|| machine.failed(format!("read kernel setting `{key}`"), None)))?;
    let reply = machine.exec(["sh", "-c", READ, "sh"].into_iter().chain(settings.keys().copied()), &[], Privilege::User).await?;
    match reply.as_slice() {
        [output @ .., 0] => {
            let decoded = str::from_utf8(output).map_err(|source| machine.malformed("kernel settings", Some(Box::new(source))))?;
            Ok(decoded.split('\0').eq_by(settings.values(), |actual, expected| actual.split_ascii_whitespace().eq(expected.split_ascii_whitespace())))
        }
        _ => Err(machine.malformed("kernel settings", None)),
    }
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const APPLY: &str = r#"PATH="/usr/sbin:/sbin${PATH:+:$PATH}" exec sysctl -w "$@""#;
    (!owner.is_empty() && !owner.starts_with('.') && owner.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')))
        .ok_or_else(|| machine.failed(format!("use `{owner}` as a sysctl profile name"), None))?;
    let file = format!("/etc/sysctl.d/{owner}.conf");
    let body = settings
        .iter()
        .map(|(key, value)| {
            (valid_key(key) && !value.contains(['\0', '\r', '\n', '#', ';'])).then(|| format!("{key} = {value}\n")).ok_or_else(|| machine.failed(format!("encode kernel setting `{key}`"), None))
        })
        .collect::<Result<String, _>>()?;
    let stored = machine.read(Path::new(&file), Privilege::Root).await?;
    match (stored.as_deref(), body.is_empty()) {
        (None, true) => Ok(false),
        (Some(_), true) => {
            machine.remove([Path::new(&file)], Privilege::Root).await?;
            Ok(true)
        }
        (native, false) => match (native == Some(body.as_bytes()), matches(machine, settings).await?) {
            (true, true) => Ok(false),
            (persisted, active) => {
                if !active {
                    let assignments = settings.iter().map(|(key, value)| format!("{key}={value}"));
                    let applied = machine.run(["sh", "-c", APPLY, "sh"].into_iter().map(str::to_owned).chain(assignments), &[], Privilege::Root).await;
                    match matches(machine, settings).await {
                        Ok(true) => (),
                        result => {
                            machine.require_success(applied?, || format!("apply kernel settings in `{file}`"))?;
                            result?.ok_or_else(|| machine.failed(format!("observe requested kernel settings from `{file}`"), None))?;
                        }
                    }
                }
                if !persisted {
                    machine.write(Path::new(&file), body.into_bytes(), WriteOptions { privilege: Privilege::Root, ..WriteOptions::default() }).await?;
                }
                Ok(true)
            }
        },
    }
}

fn valid_key(key: &str) -> bool {
    !key.starts_with('-')
        && key.split(['.', '/']).all(|segment| !segment.is_empty() && segment != "..")
        && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
}
