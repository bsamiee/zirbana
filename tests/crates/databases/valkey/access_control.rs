use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use futures::StreamExt;
use redis::{ErrorKind, ToRedisArgs, ValueCodec, from_redis_value};
use rstest::rstest;
use secrecy::SecretString;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_util::codec::Framed;
use zirbana_valkey::access_control::{AccessChange, Users};
use zirbana_valkey::{Server, ValkeyError};

const USER: &str = "portfolio_cache";
const PASSWORD: &str = "Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja";
const HASH: &str = "#1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4";
const COMMANDS: &str = "-@all +@read +@write +@hash +@connection +@transaction +@scripting +@pubsub -@dangerous \
    -scan -randomkey -dbsize -pubsub -client|tracking -function -script +script|load +script|exists +info +time";

fn granted(flags: &str, pattern: &str) -> String { format!("{flags} {HASH} ~{pattern} resetchannels &{pattern} {COMMANDS}") }

#[rstest]
#[case::valkey(USER, "on", "portfolio_cache:*")]
#[case::redis(USER, "on sanitize-payload", "portfolio_cache:*")]
#[case::literal_glob_characters(r"worker[*]?\cache", "on", r"worker\[\*\]\?\\cache:*")]
fn a_matching_user_keeps_its_password_and_literal_prefix(#[case] user: &str, #[case] flags: &str, #[case] pattern: &str) -> Result<(), Box<dyn Error>> {
    let password = SecretString::from(PASSWORD);
    let expected = granted("on", pattern);
    let observed = Users::new([format!("user {user} {}", granted(flags, pattern)).into_bytes(), b"user another on ~\xff -@all".to_vec()], &[]);
    assert_eq!(observed.plan(user, Some(&password)), None);

    let empty = Users::new([], &[]);
    let Some(AccessChange::Set { user: requested, rules, .. }) = empty.plan(user, Some(&password)) else { return Err(format!("missing ACL grant for {user}").into()) };
    assert_eq!(requested, user);
    assert_eq!(rules.to_redis_args().join(&b' '), expected.into_bytes());
    Ok(())
}

#[rstest]
#[case::disabled(|line: String| line.replace(" on ", " off "))]
#[case::another_password(|line: String| line.replace(HASH, &format!("{HASH} #e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")))]
#[case::without_password(|line: String| line.replace(HASH, "nopass"))]
#[case::skipped_payload_sanitization(|line: String| line.replace(" on ", " on skip-sanitize-payload "))]
#[case::global_command_restored(|line: String| format!("{line} +scan"))]
#[case::foreign_key_prefix(|line: String| line.replace("~portfolio_cache", "~shop_cache"))]
#[case::foreign_channel_prefix(|line: String| line.replace("&portfolio_cache", "&shop_cache"))]
#[case::limited_database(|line: String| line.replace(" -@all", " db=1 -@all"))]
#[case::selector_added(|line: String| format!("{line} (~shop_cache:* resetchannels -@all +get)"))]
#[case::role_added(|line: String| format!("{line} role=operator"))]
fn a_changed_user_is_restored_to_the_declaration(#[case] drift: fn(String) -> String) -> Result<(), Box<dyn Error>> {
    let expected = granted("on", "portfolio_cache:*");
    let line = drift(format!("user {USER} {expected}"));
    let users = Users::new([line.into_bytes()], &[]);
    let Some(AccessChange::Set { user, rules, .. }) = users.plan(USER, Some(&SecretString::from(PASSWORD))) else { return Err("drift needs a replacement ACL entry".into()) };
    assert_eq!(user, USER);
    assert_eq!(rules.to_redis_args().join(&b' '), expected.into_bytes());
    Ok(())
}

#[test]
fn observed_time_series_discovery_commands_are_removed_in_acl_order() -> Result<(), Box<dyn Error>> {
    let base = granted("on", "portfolio_cache:*");
    let entry = |rules: &str| format!("user {USER} {rules}").into_bytes();
    let commands = ["ts.mrevrange", "TS.GET", "TS.QUERYLABELS", "ts.queryindex_preview", "ts.mrange", "TS.QUERYINDEX", "ts.mget"].map(str::to_owned);
    let password = SecretString::from(PASSWORD);
    let redis = Users::new([entry(&base)], &commands);
    let Some(AccessChange::Set { rules, .. }) = redis.plan(USER, Some(&password)) else { return Err("the ACL must account for installed time series discovery commands".into()) };
    let restricted = format!("{base} -ts.queryindex -ts.querylabels -ts.mget -ts.mrange -ts.mrevrange");
    assert_eq!(rules.to_redis_args().join(&b' '), restricted.as_bytes());
    assert_eq!(Users::new([entry(&restricted)], &commands).plan(USER, Some(&password)), None);
    assert_eq!(Users::new([entry(&base)], &[]).plan(USER, Some(&password)), None);
    Ok(())
}

#[test]
fn retirement_keeps_the_administrator_roles_and_other_user_names() {
    let lines = [b"user default on nopass ~* &* +@all".to_vec(), b"role portfolio_cache -@all".to_vec(), b"user portfolio_cache_archive on nopass ~* &* +@all".to_vec()];
    let role_and_neighbor = Users::new(lines.clone(), &[]);
    assert_eq!(role_and_neighbor.plan(USER, None), None);
    assert_eq!(role_and_neighbor.plan("default", None), None);
    assert_eq!(role_and_neighbor.plan("default", Some(&SecretString::from(PASSWORD))), None);

    let users = Users::new(lines.into_iter().chain([b"user portfolio_cache off -@all".to_vec()]), &[]);
    assert_matches!(users.plan(USER, None), Some(AccessChange::Delete { user, .. }) if user == USER);
}

// --- [REDIS TRANSACTIONS] --------------------------------------------------------------

async fn request(peer: &mut Framed<TcpStream, ValueCodec>) -> Result<Vec<String>, Box<dyn Error>> { Ok(from_redis_value(peer.next().await.ok_or("Redis client closed before sending a command")??)?) }

async fn expect(peer: &mut Framed<TcpStream, ValueCodec>, command: &[&str]) -> Result<(), Box<dyn Error>> {
    assert_eq!(request(peer).await?, command, "next command of the client");
    Ok(())
}

async fn login(listener: &TcpListener) -> Result<Framed<TcpStream, ValueCodec>, Box<dyn Error>> {
    let mut peer = Framed::new(listener.accept().await?.0, ValueCodec::default());
    expect(&mut peer, &["AUTH", "default", PASSWORD]).await?;
    for property in ["LIB-NAME", "LIB-VER"] {
        assert_matches!(request(&mut peer).await?.as_slice(), [client, setinfo, key, _] if client == "CLIENT" && setinfo == "SETINFO" && key == property);
    }
    Ok(peer)
}

async fn batch(peer: &mut Framed<TcpStream, ValueCodec>, changes: bool, reply: &[u8]) -> Result<(), Box<dyn Error>> {
    expect(peer, &["MULTI"]).await?;
    peer.get_mut().write_all(b"+OK\r\n").await?;
    if changes {
        let set = request(peer).await?;
        let (command, rules) = set.split_at_checked(4).ok_or("incomplete ACL SETUSER")?;
        assert_eq!(command, ["ACL", "SETUSER", USER, "reset"], "the rules replace the ones a user holds");
        assert_eq!(rules.join(" "), granted("on", "portfolio_cache:*"), "rules of {USER}");
        peer.get_mut().write_all(b"+QUEUED\r\n").await?;
        expect(peer, &["ACL", "DELUSER", "old_cache"]).await?;
        peer.get_mut().write_all(b"+QUEUED\r\n").await?;
    }
    expect(peer, &["ACL", "SAVE"]).await?;
    peer.get_mut().write_all(b"+QUEUED\r\n").await?;
    expect(peer, &["EXEC"]).await?;
    peer.get_mut().write_all(reply).await?;
    Ok(())
}

#[tokio::test]
async fn each_acl_command_and_durability_have_independent_outcomes() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("assigned Redis port")?;
    let password = SecretString::from(PASSWORD);
    let budget = Duration::from_secs(3);
    let responses = async {
        let mut peer = login(&listener).await?;
        peer.get_mut().write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
        let entries = b"*2\r\n$24\r\nuser old_cache off -@all\r\n$22\r\nuser foreign\xff on -@all\r\n";
        let mut observation =
            BTreeMap::from([(["ACL", "LIST"].map(str::to_owned).to_vec(), entries.as_slice()), (["COMMAND", "LIST", "FILTERBY", "PATTERN", "ts.*"].map(str::to_owned).to_vec(), b"*0\r\n".as_slice())]);
        for _ in 0..observation.len() {
            let requested = request(&mut peer).await?;
            let answer = observation.remove(&requested).ok_or_else(|| format!("unexpected Redis observation request {requested:?}"))?;
            peer.get_mut().write_all(answer).await?;
        }
        batch(&mut peer, true, b"*3\r\n-ERR Error in ACL SETUSER modifier\r\n:1\r\n+OK\r\n").await?;
        batch(&mut peer, true, b"*3\r\n+OK\r\n:0\r\n-ERR There was an error trying to save the ACLs\r\n").await?;
        batch(&mut peer, false, b"*1\r\n+OK\r\n").await?;
        assert_eq!(request(&mut peer).await?, ["MULTI"]);
        peer.get_mut().write_all(b"+OK\r\n").await?;
        assert_eq!(request(&mut peer).await?, ["ACL", "SAVE"]);
        peer.get_mut().write_all(b"-NOPERM this user has no permissions to run the 'acl|save' command\r\n").await?;
        assert_eq!(request(&mut peer).await?, ["EXEC"]);
        peer.get_mut().write_all(b"-EXECABORT Transaction discarded because of previous errors.\r\n").await?;
        batch(&mut peer, true, b"*3\r\n$-1\r\n:1\r\n:1\r\n").await?;
        batch(&mut peer, false, b"*0\r\n").await
    };
    let applied = async {
        let server = Server::connect(port, &password, budget).await?;
        let observed = server.observe().await?;
        let changes = [observed.plan(USER, Some(&password)).ok_or("missing grant")?, observed.plan("old_cache", None).ok_or("held user")?];
        let first = server.apply(&changes).await?;
        assert_matches!(first.users.as_slice(), [(user, Err(ValkeyError::Command { user: subject, command: "ACL SETUSER", source })), ("old_cache", Ok(()))]
            if *user == USER && subject == USER && source.code() == Some("ERR") && source.detail() == Some("Error in ACL SETUSER modifier"));
        first.saved?;

        let second = server.apply(&changes).await?;
        assert_matches!(second.users.as_slice(), [(USER, Ok(())), ("old_cache", Ok(()))]);
        assert_matches!(second.saved, Err(ValkeyError::Command { user, command: "ACL SAVE", source })
            if user == "default" && source.code() == Some("ERR") && source.detail() == Some("There was an error trying to save the ACLs"));

        let retried = server.apply(&[]).await?;
        assert!(retried.users.is_empty());
        retried.saved?;

        assert_matches!(server.apply(&[]).await, Err(ValkeyError::Command { user, command: "EXEC", source })
            if user == "default" && source.code() == Some("EXECABORT") && source.clone().into_server_errors().is_some_and(|errors| matches!(errors.as_ref(), [(0, error)]
                if error.code() == "NOPERM" && error.details() == Some("this user has no permissions to run the 'acl|save' command"))));
        let malformed = server.apply(&changes).await?;
        assert_matches!(malformed.users.as_slice(), [(USER, Err(ValkeyError::Command { command: "ACL SETUSER", source, .. })), ("old_cache", Ok(()))]
            if source.kind() == ErrorKind::UnexpectedReturnType);
        assert_matches!(malformed.saved, Err(ValkeyError::Command { command: "ACL SAVE", source, .. }) if source.kind() == ErrorKind::UnexpectedReturnType);
        assert_matches!(server.apply(&[]).await, Err(ValkeyError::Command { user, command: "EXEC", source })
            if user == "default" && source.kind() == ErrorKind::UnexpectedReturnType);
        Ok::<(), Box<dyn Error>>(())
    };
    let (delivered, settled) = timeout(budget, async { tokio::join!(responses, applied) }).await?;
    delivered?;
    settled?;
    Ok(())
}

#[tokio::test]
async fn the_supplied_deadline_bounds_authentication_and_later_replies() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("assigned Redis port")?;
    let password = SecretString::from(PASSWORD);
    let budget = Duration::from_millis(80);
    let watchdog = Duration::from_millis(400);
    let (authentication, silent) = timeout(watchdog, async { tokio::join!(Server::connect(port, &password, budget), login(&listener)) }).await?;
    let silent = silent?;
    assert_matches!(authentication, Err(ValkeyError::Connection { port: subject, source }) if subject == port && source.is_timeout());
    drop(silent);

    let refused = async {
        let mut peer = login(&listener).await?;
        peer.get_mut().write_all(b"-WRONGPASS invalid username-password pair or user is disabled.\r\n+OK\r\n+OK\r\n").await?;
        Ok::<_, Box<dyn Error>>(peer)
    };
    let (denied, rejected) = timeout(watchdog, async { tokio::join!(Server::connect(port, &password, budget), refused) }).await?;
    drop(rejected?);
    assert_matches!(denied, Err(ValkeyError::Command { user, command: "AUTH", source })
        if user == "default" && source.kind() == ErrorKind::AuthenticationFailed && source.code() == Some("WRONGPASS"));

    let withheld = async {
        let mut peer = login(&listener).await?;
        peer.get_mut().write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
        assert_eq!(request(&mut peer).await?, ["MULTI"]);
        peer.get_mut().write_all(b"+OK\r\n").await?;
        assert_eq!(request(&mut peer).await?, ["ACL", "SAVE"]);
        peer.get_mut().write_all(b"+QUEUED\r\n").await?;
        assert_eq!(request(&mut peer).await?, ["EXEC"]);
        Ok::<_, Box<dyn Error>>(peer)
    };
    let applied = async { Server::connect(port, &password, budget).await?.apply(&[]).await };
    let (outcome, peer) = timeout(watchdog, async { tokio::join!(applied, withheld) }).await?;
    let _peer = peer?;
    assert_matches!(outcome, Err(ValkeyError::Command { user, command: "EXEC", source }) if user == "default" && source.is_timeout());
    Ok(())
}
