//! SeaweedFS, the member of the object storage category, by the containers of its `machine` form.

use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_types::{Generated, Http, HttpPath, HttpProbe, Name, Ready};

use crate::{Machine, Server};

/// Port its S3 API listens on in its network.
pub(crate) const S3: NonZero<u16> = NonZero::new(8333).unwrap();

/// One node serving S3 under decision 265's flags through its image entrypoint's own `server` case, its admin identity and key-encryption key
/// from its variables (decision 266), ready once its S3 port's `/healthz` answers (decision 261).
///
/// That case passes `-dir=/data`, `-master.volumeSizeLimitMB=1024`, and `-volume.max=0` where the command holds none, and runs `weed` before a
/// first word it holds no case for (SeaweedFS 4.55 `docker/entrypoint.sh:116-122`, `:152-153`).
pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    let flags = ["-ip=127.0.0.1", "-ip.bind=0.0.0.0", "-s3", "-volume.preStopSeconds=1", "-master.telemetry=false", "-s3.autoCreateBucket=false", "-s3.iam.readOnly=false", "-s3.allowedOrigins="];
    let env = [("AWS_ACCESS_KEY_ID", Generated::AccessKeyId), ("AWS_SECRET_ACCESS_KEY", Generated::SecretAccessKey), ("WEED_S3_SSE_KEK", Generated::KeyEncryptionKey)];
    #[expect(clippy::expect_used, reason = "`/healthz` opens with `/` and holds no whitespace or control character, all `HttpPath` refuses")]
    let healthz = HttpPath::try_new("/healthz").expect("a path");
    Some(Machine {
        server: Server {
            command: NEVec::from(("server".to_owned(), flags.iter().map(|flag| (*flag).to_owned()).chain([format!("-s3.port={S3}")]).collect())),
            env: env.into_iter().map(|(variable, secret)| Some((variable, secrets.get(&secret)?.clone()))).collect::<Option<_>>()?,
            user: None,
            port: S3,
            volume: Some("/data"),
            ready: Ready::Http(HttpProbe { http: Http { port: Some(S3), path: healthz }, .. }),
            uploads: Vec::new(),
        },
        pooler: None,
    })
}
