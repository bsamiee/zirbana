use std::ffi::OsStr;

use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::{CommandOutput, Privilege};

use crate::errors::MachineError;

pub(crate) async fn batch<const N: usize>(connection: &Connection, probes: [&str; N], arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<[CommandOutput; N], MachineError> {
    let malformed = || MachineError::reading(connection, "host probe response");
    match N {
        0 => core::array::try_from_fn(|_| Err(malformed())),
        _ => {
            const SCRIPT: &str = r#"
                export LC_ALL=C PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
                exec 3>&1
                probe() {
                    errors=$(
                        {
                            output=$(sh -c -- "$@" 3>&-; status=$?; printf .; exit "$status")
                            status=$?
                            printf '%s\0%s\0' "$status" "${output%.}" >&3
                        } 2>&1
                        printf .
                    )
                    printf '%s\0' "${errors%.}"
                }
            "#;
            let invocations = (1..=N).map(|index| format!(r#"run "${{{index}}}" "$@""#)).collect::<Vec<_>>().join("\n");
            let script = format!(
                r#"{SCRIPT}
                run() {{
                    command=$1
                    shift {shift}
                    probe "$command" sh "$@"
                }}
                {invocations}
            "#,
                shift = N + 1
            );
            let arguments = arguments.into_iter().map(|argument| argument.as_ref().to_owned());
            let reply = connection.exec(["sh", "-c", &script, "sh"].into_iter().chain(probes).map(OsStr::new).map(OsStr::to_owned).chain(arguments), &[], Privilege::Login).await?;
            let mut fields = reply.strip_suffix(&[0]).ok_or_else(malformed)?.split(|&byte| byte == 0);
            let outputs = core::array::try_from_fn(|_| {
                let [status, stdout, stderr] = fields.next_chunk().map_err(|_| malformed())?;
                Ok::<_, MachineError>(CommandOutput {
                    status: str::from_utf8(status)
                        .map_err(|source| MachineError::decoding(connection, "host probe exit status", source))?
                        .parse()
                        .map_err(|source| MachineError::decoding(connection, "host probe exit status", source))?,
                    stdout: stdout.to_vec(),
                    stderr: stderr.to_vec(),
                })
            })?;
            fields.next().is_none().then_some(outputs).ok_or_else(malformed)
        }
    }
}

pub(crate) fn json<T: serde::de::DeserializeOwned>(connection: &Connection, field: &str, bytes: &[u8]) -> Result<T, MachineError> {
    let mut reader = serde_json::Deserializer::from_slice(bytes);
    let decoded = serde_path_to_error::deserialize(&mut reader).map_err(|source| MachineError::decoding(connection, field, source))?;
    reader.end().map_err(|source| MachineError::decoding(connection, field, source))?;
    Ok(decoded)
}
