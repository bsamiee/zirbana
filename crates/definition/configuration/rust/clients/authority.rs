use core::error::Error;
use core::iter::successors;
use std::{fs, io};

use super::Process;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn read<T, E: Error + 'static>(
    process: &Process,
    decode: impl FnOnce(&[u8]) -> Result<T, E>,
) -> io::Result<Option<T>> {
    let Some(file) = process.authority.as_ref().filter(|_| process.tls) else {
        return Ok(None);
    };
    let unreadable = |kind, error: &(dyn Error + 'static)| {
        let causes = successors(Some(error), |&error| error.source()).map(ToString::to_string);
        let causes = causes.collect::<Vec<_>>().join(": ");
        let reason = format!("no certificate authority can be read from `{file}`: {causes}");
        io::Error::new(kind, reason)
    };
    let pem = fs::read(file).map_err(|error| unreadable(error.kind(), &error))?;
    decode(&pem).map(Some).map_err(|error| unreadable(io::ErrorKind::InvalidData, &error))
}
