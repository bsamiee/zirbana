use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use jiff::Timestamp;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::time::timeout;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, home_identity};
use zirbana_docker::expiry::{Deadline, Observation};
use zirbana_docker::{Docker, DockerError, Host};

use super::{NOW, container, set};

#[tokio::test]
async fn clearing_a_sweep_keeps_changed_candidates_and_records_confirmed_removal() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::TempDir::new_in("/tmp")?;
    let home = EngineHome::User(directory.path());
    let socket = directory.path().join("engine.sock");
    let engine = UnixListener::bind(&socket)?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let ids = ["b2", "40", "85", "e8"].map(|bytes| bytes.repeat(32));
    let [replaced, renewed, removed, orphan] = ids.each_ref().map(String::as_str);
    let [original, changed, confirmed] = ["9d", "c7", "38"].map(|bytes| bytes.repeat(32));
    let expired = "2026-11-24T11:00:00Z";
    let extended: Timestamp = "2026-11-25T12:00:00Z".parse()?;
    let initial = Deadline { at: expired.parse()?, accepted: 2 };
    let later = Deadline { at: extended, accepted: 3 };

    let observed = Observation {
        containers: [(replaced, &original), (renewed, &original), (removed, &confirmed)]
            .map(|(id, generation)| container(id, &[("zirbana.time", "1h"), ("zirbana.deadline", expired), ("zirbana.expiry", generation)]))
            .into(),
        deadlines: [replaced, renewed, removed, orphan].map(|id| (id.to_owned(), initial.clone())).into(),
        ..Observation::default()
    };
    let sweep = observed.expired(&NAMESPACE, NOW, NOW);
    assert_eq!((&sweep.containers, &sweep.deadlines), (&set(&[replaced, renewed, removed]), &set(&[replaced, renewed, removed, orphan])));

    let deadlines = home.path(Location::Directory(Directory::Deadlines));
    fs_err::create_dir_all(&deadlines)?;
    let initial = serde_json::to_vec(&initial)?;
    let later = serde_json::to_vec(&later)?;
    let record = |id| home.path(Location::Deadline { id });
    [(replaced, &initial), (renewed, &later), (removed, &initial), (orphan, &initial)].into_iter().try_for_each(|(id, bytes)| fs_err::write(record(id), bytes))?;

    let identity = home_identity(home)?;
    let expected = BTreeMap::from([
        (replaced, vec![("GET", "/json")]),
        (renewed, vec![("GET", "/json")]),
        (removed, vec![("GET", "/json"), ("GET", "/json"), ("POST", "/stop"), ("DELETE", ""), ("GET", "/json")]),
    ]);
    let inspections = async {
        let mut received = BTreeMap::<_, Vec<_>>::new();
        let generations = BTreeMap::from([(replaced, &changed), (renewed, &original), (removed, &confirmed)]);
        for _ in 0..expected.values().map(Vec::len).sum::<usize>() {
            let (stream, _) = engine.accept().await?;
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream.read_line(&mut request).await?;
            let mut parts = request.split_ascii_whitespace();
            let method = parts.next().unwrap_or_default();
            let route = parts.next().and_then(|path| path.rsplit_once("/containers/")).map(|(_, resource)| resource.split_once('?').map_or(resource, |(path, _)| path));
            let (id, action) = route.map(|route| route.split_at(route.find('/').unwrap_or(route.len()))).ok_or_else(|| io::Error::other(format!("unexpected Docker request {request:?}")))?;
            let (&id, generation) = generations.get_key_value(id).ok_or_else(|| io::Error::other(format!("unexpected Docker request {request:?}")))?;
            let requests = received.entry(id).or_default();
            let &(verb, path) = expected.get(id).and_then(|steps| steps.get(requests.len())).ok_or_else(|| io::Error::other(format!("unexpected extra Docker request {request:?}")))?;
            assert_eq!((method, action), (verb, path), "Docker request for {id}");
            let mut headers = (&mut stream).lines();
            while headers.next_line().await?.is_some_and(|line| !line.is_empty()) {}
            let (status, reply) = match (verb, requests.as_slice()) {
                ("GET", []) => (
                    "200 OK",
                    json!({"Id":id, "Config":{"Labels":{
                        "zirbana.time":"1h", "zirbana.deadline":expired, "zirbana.expiry":generation
                    }}})
                    .to_string(),
                ),
                ("GET", _) => ("404 Not Found", json!({"message":format!("No such container: {id}")}).to_string()),
                _ => ("204 No Content", String::new()),
            };
            let frame = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
            stream.get_mut().write_all(frame.as_bytes()).await?;
            stream.get_mut().shutdown().await?;
            requests.push((verb, path));
        }
        Ok::<_, io::Error>(received)
    };
    let (result, inspected) = timeout(Duration::from_secs(5), async {
        let namespace = NAMESPACE;
        tokio::join!(docker.remove_expired(&namespace, &identity, &deadlines, sweep, NOW, NonZero::<usize>::MIN), inspections)
    })
    .await?;
    let inspected = inspected?;
    let failures = result.err().ok_or_else(|| io::Error::other("both changed removal candidates should have been refused"))?;
    let mut refused = Vec::from(failures)
        .into_iter()
        .map(|failure| match failure {
            DockerError::Renewed { container, at } => Ok((container, Some(at))),
            DockerError::Missing { subject } => Ok((subject, None)),
            other => Err(other),
        })
        .collect::<Result<Vec<_>, _>>()?;
    refused.sort_unstable();
    assert_eq!(refused, [(renewed.to_owned(), Some(extended)), (format!("expiry of container {replaced}"), None)], "the generation change and renewal belong to different Docker IDs");
    assert_eq!(inspected, expected, "only the unchanged container is stopped, deleted, and checked for absence");
    let settled = deadlines.join(format!(".expiry.{confirmed}"));
    assert_eq!(zirbana::decoding::read::<serde_json::Value>(&fs_err::read(&settled)?)?, json!({"at":expired, "accepted":0}));
    let remaining = fs_err::read_dir(&deadlines)?.map(|file| file.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()?;
    assert_eq!(
        (fs_err::read(record(replaced))?, fs_err::read(record(renewed))?, remaining),
        (initial, later, BTreeSet::from([record(replaced), record(renewed), settled])),
        "changed records survive, the confirmed removal leaves its generation receipt, and the orphan is retired"
    );
    Ok(())
}
