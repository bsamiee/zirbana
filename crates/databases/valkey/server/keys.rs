use core::{future::ready, iter};
use std::io::{self, ErrorKind};

use futures::stream::{self, TryChunksError, TryStreamExt};
use redis::{AsyncCommands, Cmd, IntegerReplyOrNoOp, RedisError, ScanOptions, Value, from_redis_value, parse_redis_value_async, pipe};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use super::{SCAN_COUNT, Server};
use crate::acl::pattern;
use crate::{ValkeyError, key_prefix};

// --- [VALUES] --------------------------------------------------------------------------

const TRANSFER_COUNT: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    // --- [EXPORT]

    pub async fn export_keys(&self, namespace: &str, omits: impl Fn(&[u8]) -> bool, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
        let (prefix, mut scanning) = (key_prefix(namespace), self.0.clone());
        let matching = ScanOptions::default().with_pattern(pattern(namespace)).with_count(SCAN_COUNT);
        let keys = scanning.scan_options::<Vec<u8>>(matching).await.map_err(ValkeyError::command("SCAN"))?;
        let names = keys.try_filter_map(|key| ready(Ok(key.strip_prefix(prefix.as_bytes()).filter(|name| !omits(name)).map(<[u8]>::to_vec))));
        let batches = names.try_chunks(TRANSFER_COUNT).map_err(|TryChunksError(_, source)| ValkeyError::command("SCAN")(source));
        let exporting = batches.try_fold((output, 0), async |(output, exported), names| {
            let entries = self.entries(&prefix, &names).await?;
            output.write_all(&entries.concat()).await.map_err(|source| ValkeyError::Transfer { source })?;
            Ok((output, exported + entries.len() as u64))
        });
        let (output, exported) = exporting.await?;
        let finishing = async {
            output.write_all(format!(":{exported}\r\n").as_bytes()).await?;
            output.flush().await
        };
        finishing.await.map(|()| exported).map_err(|source| ValkeyError::Transfer { source })
    }

    async fn entries(&self, prefix: &str, names: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, ValkeyError> {
        let mut reading = pipe();
        names.iter().map(|name| [prefix.as_bytes(), name].concat()).for_each(|key| _ = reading.pttl(&key).cmd("DUMP").arg(&key));
        let values = reading.atomic().query_async::<Vec<(IntegerReplyOrNoOp, Option<Vec<u8>>)>>(&mut self.0.clone()).await.map_err(ValkeyError::command("DUMP"))?;
        let present = iter::zip(names, values).filter_map(|(name, (lifetime, value))| {
            let milliseconds = match lifetime {
                IntegerReplyOrNoOp::IntegerReply(remaining) => remaining.max(1),
                IntegerReplyOrNoOp::ExistsButNotRelevant => 0,
                _ => return None,
            };
            Some(Cmd::new().arg(name).arg(milliseconds).arg(value?).get_packed_command())
        });
        Ok(present.collect())
    }

    // --- [IMPORT]

    pub async fn import_keys(&self, namespace: &str, input: &mut (impl AsyncRead + Unpin)) -> Result<u64, ValkeyError> {
        let prefix = key_prefix(namespace);
        let malformed = |source: RedisError| ValkeyError::Transfer { source: io::Error::new(ErrorKind::InvalidData, source) };
        let entries = stream::try_unfold((input, None), async |(input, decoder)| {
            let mut decoder = decoder.unwrap_or_default();
            match parse_redis_value_async(&mut decoder, input).await.map_err(malformed)? {
                Value::Int(_) => Ok(None),
                entry => from_redis_value::<(Vec<u8>, u64, Vec<u8>)>(entry).map(|entry| Some((entry, (input, Some(decoder))))).map_err(|source| malformed(source.into())),
            }
        });
        let batches = entries.try_chunks(TRANSFER_COUNT).map_err(|TryChunksError(_, source)| source);
        let importing = batches.try_fold(0, async |imported, entries| {
            let mut writing = pipe();
            entries.iter().for_each(|(name, milliseconds, value)| _ = writing.cmd("RESTORE").arg(([prefix.as_bytes(), name].concat(), milliseconds, value, "REPLACE")).ignore());
            writing.query_async::<()>(&mut self.0.clone()).await.map_err(ValkeyError::command("RESTORE"))?;
            Ok(imported + entries.len() as u64)
        });
        importing.await
    }
}
