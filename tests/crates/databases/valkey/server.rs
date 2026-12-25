use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use futures::StreamExt;
use redis::{ErrorKind, ValueCodec, from_redis_value};
use rstest::rstest;
use secrecy::SecretString;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_util::codec::Framed;
use zirbana_valkey::{Server, ValkeyError};

// --- [VALUES] --------------------------------------------------------------------------

const USER: &str = "portfolio_cache";
const PASSWORD: &str = "Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja";
const HASH: &str = "#1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4";
const BUDGET: Duration = Duration::from_secs(3);
const OK: &[u8] = b"+OK\r\n";
const SAVED: &[&str] = &["MULTI", "ACL SAVE", "EXEC"];

// --- [FIXTURES] ------------------------------------------------------------------------

fn granted(user: &str) -> String {
    format!(
        "on {HASH} ~{user}:* resetchannels &{user}:* -@all +@read +@write +@hash +@connection +@transaction +@scripting +@pubsub -@dangerous \
         -ft._dropifx -scan -ts.mget -pubsub -client|tracking -function -script +script|load +script|exists +info +time"
    )
}

fn bulk(text: &str) -> String { format!("${}\r\n{text}\r\n", text.len()) }

fn array(items: impl ExactSizeIterator<Item = String>) -> String { format!("*{}\r\n{}", items.len(), items.collect::<String>()) }

fn commands() -> String {
    let command = |(name, flag, key, category): (&str, &str, i64, &str)| {
        let list = |item: &str| array([bulk(item)].into_iter());
        format!("*10\r\n{}:2\r\n{}:{key}\r\n:{key}\r\n:{key}\r\n{}*0\r\n*0\r\n*0\r\n", bulk(name), list(flag), list(category))
    };
    let table = [
        ("get", "readonly", 1, "@read"),
        ("TS.MGET", "readonly", 0, "@read"),
        ("scan", "readonly", 0, "@read"),
        ("keys", "readonly", 0, "@dangerous"),
        ("FT._DROPIFX", "write", 0, "@write"),
        ("ping", "fast", 0, "@connection"),
    ];
    array(table.into_iter().map(command))
}

async fn opened(listener: &TcpListener, answer: &[u8]) -> Result<Framed<TcpStream, ValueCodec>, Box<dyn Error>> {
    let mut peer = Framed::new(listener.accept().await?.0, ValueCodec::default());
    for expected in ["AUTH default", "CLIENT SETINFO", "CLIENT SETINFO"] {
        let request = from_redis_value::<Vec<String>>(peer.next().await.ok_or("Redis client closed before it signed in")??)?.join(" ");
        assert!(request.starts_with(expected), "{request} opens the session");
    }
    peer.get_mut().write_all(answer).await?;
    peer.get_mut().write_all(OK).await?;
    peer.get_mut().write_all(OK).await?;
    Ok(peer)
}

async fn reconciled(held: &[&str], users: &[(&str, bool)], executed: &[u8]) -> Result<(Vec<String>, Vec<ValkeyError>), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("assigned Redis port")?;
    let password = SecretString::from(PASSWORD);
    let serving = async {
        let mut peer = opened(&listener, OK).await?;
        let mut requests = Vec::new();
        while requests.last().is_none_or(|last| last != "EXEC") {
            let request = from_redis_value::<Vec<String>>(peer.next().await.ok_or("Redis client closed during a change")??)?.join(" ");
            let answer = match request.as_str() {
                "ACL LIST" => array(held.iter().map(|line| bulk(line))).into_bytes(),
                "COMMAND" => commands().into_bytes(),
                "MULTI" => OK.to_vec(),
                "EXEC" => executed.to_vec(),
                _ => b"+QUEUED\r\n".to_vec(),
            };
            peer.get_mut().write_all(&answer).await?;
            requests.extend((!matches!(request.as_str(), "ACL LIST" | "COMMAND")).then_some(request));
        }
        Ok::<_, Box<dyn Error>>(requests)
    };
    let changing = async {
        let users = users.iter().map(|&(user, has_password)| (user, has_password.then_some(&password).into_iter().collect())).collect::<BTreeMap<_, _>>();
        Ok::<_, Box<dyn Error>>(Server::connect(port, &password, BUDGET).await?.reconcile(&users).await.err().map_or_default(Vec::from))
    };
    let (requests, failures) = timeout(BUDGET, async { tokio::join!(serving, changing) }).await?;
    Ok((requests?, failures?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::valkey("on")]
#[case::redis("on sanitize-payload")]
#[tokio::test]
async fn a_matching_user_changes_nothing(#[case] flags: &str) -> Result<(), Box<dyn Error>> {
    let line = format!("user {USER} {}", granted(USER)).replace(" on ", &format!(" {flags} "));
    assert_eq!(reconciled(&["user another on ~* -@all", &line], &[(USER, true)], b"*1\r\n+OK\r\n").await?.0, SAVED);
    Ok(())
}

#[rstest]
#[case::absent(|_| String::new())]
#[case::disabled(|line: String| line.replace(" on ", " off "))]
#[case::another_password(|line: String| line.replace(HASH, &format!("{HASH} #e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")))]
#[case::without_password(|line: String| line.replace(HASH, "nopass"))]
#[case::skipped_payload_sanitization(|line: String| line.replace(" on ", " on skip-sanitize-payload "))]
#[case::unscoped_command_restored(|line: String| line.replace(" -ts.mget", ""))]
#[case::foreign_key_prefix(|line: String| line.replace("~portfolio_cache", "~shop_cache"))]
#[case::foreign_channel_prefix(|line: String| line.replace("&portfolio_cache", "&shop_cache"))]
#[case::limited_database(|line: String| line.replace(" -@all", " db=1 -@all"))]
#[case::selector_added(|line: String| format!("{line} (~shop_cache:* resetchannels -@all +get)"))]
#[case::role_added(|line: String| format!("{line} role=operator"))]
#[tokio::test]
async fn a_changed_user_returns_to_its_scope_and_reaches_no_command_without_keys(#[case] drift: fn(String) -> String) -> Result<(), Box<dyn Error>> {
    let line = drift(format!("user {USER} {}", granted(USER)));
    let (requests, _) = reconciled(&[&line], &[(USER, true)], b"*3\r\n+OK\r\n+OK\r\n+OK\r\n").await?;
    let ends_sessions = line.contains("#e3b0") || line.contains("nopass");
    let ended = ends_sessions.then(|| format!("CLIENT KILL USER {USER} SKIPME yes"));
    let expected = [Some("MULTI".to_owned()), Some(format!("ACL SETUSER {USER} reset {}", granted(USER))), ended, Some("ACL SAVE".to_owned()), Some("EXEC".to_owned())];
    assert_eq!(requests, expected.into_iter().flatten().collect::<Vec<_>>(), "a dropped password ends the sessions it opened");
    Ok(())
}

#[tokio::test]
async fn a_name_with_glob_characters_stays_literal_in_its_scope() -> Result<(), Box<dyn Error>> {
    let (requests, _) = reconciled(&[], &[(r"worker[*]?\cache", true)], b"*2\r\n+OK\r\n+OK\r\n").await?;
    let expected = format!(r"ACL SETUSER worker[*]?\cache reset {}", granted(r"worker\[\*\]\?\\cache"));
    assert_eq!(requests.get(1), Some(&expected));
    Ok(())
}

#[rstest]
#[case::held(&["user portfolio_cache off -@all"], &["MULTI", "ACL DELUSER portfolio_cache", "ACL SAVE", "EXEC"])]
#[case::absent(&["role portfolio_cache -@all", "user portfolio_cache_archive on nopass ~* &* +@all"], SAVED)]
#[tokio::test]
async fn a_user_without_a_password_leaves_and_its_neighbors_stay(#[case] held: &[&str], #[case] expected: &[&str]) -> Result<(), Box<dyn Error>> {
    assert_eq!(reconciled(held, &[(USER, false)], b"*2\r\n:1\r\n+OK\r\n").await?.0, expected);
    Ok(())
}

#[tokio::test]
async fn the_administrator_keeps_every_command_under_its_new_password() -> Result<(), Box<dyn Error>> {
    let (requests, _) = reconciled(&["user default on nopass ~* &* +@all"], &[("default", true)], b"*2\r\n+OK\r\n+OK\r\n").await?;
    assert_eq!(requests.get(1), Some(&format!("ACL SETUSER default reset on {HASH} ~* &* +@all")));
    Ok(())
}

#[rstest]
#[case::user(b"*3\r\n:1\r\n-ERR Error in ACL SETUSER modifier\r\n+OK\r\n", USER, "ACL SETUSER", "Error in ACL SETUSER modifier")]
#[case::durability(b"*3\r\n:1\r\n+OK\r\n-ERR There was an error trying to save the ACLs\r\n", "default", "ACL SAVE", "There was an error trying to save the ACLs")]
#[tokio::test]
async fn each_change_and_its_durability_have_independent_outcomes(#[case] executed: &[u8], #[case] user: &str, #[case] command: &str, #[case] detail: &str) -> Result<(), Box<dyn Error>> {
    let (_, failures) = reconciled(&["user old_cache off -@all"], &[("old_cache", false), (USER, true)], executed).await?;
    assert_matches!(failures.as_slice(), [ValkeyError::Command { user: refused, command: sent, source }] if (refused.as_str(), *sent, source.detail()) == (user, command, Some(detail)));
    Ok(())
}

#[tokio::test]
async fn the_supplied_deadline_bounds_authentication_and_later_replies() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("assigned Redis port")?;
    let (password, budget, watchdog) = (SecretString::from(PASSWORD), Duration::from_millis(80), Duration::from_millis(400));
    let (silent, opening) = timeout(watchdog, async { tokio::join!(listener.accept(), Server::connect(port, &password, budget)) }).await?;
    let _silent = silent?;
    assert_matches!(opening, Err(ValkeyError::Connection { port: subject, source }) if subject == port && source.is_timeout());

    let refusal = b"-WRONGPASS invalid username-password pair or user is disabled.\r\n";
    let (peer, denied) = timeout(watchdog, async { tokio::join!(opened(&listener, refusal), Server::connect(port, &password, budget)) }).await?;
    drop(peer?);
    assert_matches!(denied, Err(ValkeyError::Command { user, command: "AUTH", source }) if user == "default" && source.kind() == ErrorKind::AuthenticationFailed);

    let (withheld, server) = timeout(watchdog, async { tokio::join!(opened(&listener, OK), Server::connect(port, &password, budget)) }).await?;
    let _withheld = withheld?;
    let outcome = timeout(watchdog, server?.reconcile(&BTreeMap::new())).await?;
    assert_matches!(outcome.map_err(Vec::from).as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { user, command: "ACL LIST", source }]) if user == "default" && source.is_timeout());
    Ok(())
}

#[tokio::test]
async fn statistics_keep_the_clock_of_the_server_and_the_keys_of_each_database() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("assigned Redis port")?;
    let password = SecretString::from(PASSWORD);
    let serving = async {
        let mut peer = opened(&listener, OK).await?;
        let request = from_redis_value::<Vec<String>>(peer.next().await.ok_or("Redis client closed before it asked")??)?.join(" ");
        peer.get_mut().write_all(bulk("# Server\r\nserver_time_usec:1798000000000000\r\nused_memory:512\r\n# Keyspace\r\ndb0:keys=7,expires=2,avg_ttl=0\r\n").as_bytes()).await?;
        Ok::<_, Box<dyn Error>>(request)
    };
    let (request, sample) = timeout(BUDGET, async { tokio::join!(serving, async { Server::connect(port, &password, BUDGET).await?.statistics().await }) }).await?;
    let sample = sample?;
    assert_eq!((request?.as_str(), sample.time.as_second(), sample.get::<u64>("used_memory")), ("INFO ALL", 1_798_000_000, Some(512)));
    assert_eq!(sample.databases.get(&0).and_then(|space| space.get("keys")), Some(&7));
    Ok(())
}
