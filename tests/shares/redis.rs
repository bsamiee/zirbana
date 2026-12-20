use redis::acl::Rule;
use rstest::rstest;
use secrecy::SecretString;
use zirbana_shares::redis::{Access, Change, User, plan, rules};

const USER: &str = "portfolio_cache";
const PASSWORD: &str = "Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja";

fn acl_readback(prefix: &str) -> User {
    User {
        flags: vec![Rule::On],
        passwords: vec![Rule::AddHashedPass("1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4".to_owned())],
        commands: vec![
            Rule::AddCategory("all".to_owned()),
            Rule::RemoveCategory("admin".to_owned()),
            Rule::RemoveCategory("dangerous".to_owned()),
            Rule::RemoveCommand("scan".to_owned()),
            Rule::RemoveCommand("randomkey".to_owned()),
            Rule::RemoveCommand("dbsize".to_owned()),
            Rule::RemoveCommand("pubsub".to_owned()),
            Rule::RemoveCommand("client|tracking".to_owned()),
            Rule::RemoveCommand("function".to_owned()),
            Rule::RemoveCommand("script|flush".to_owned()),
            Rule::RemoveCommand("script|kill".to_owned()),
            Rule::AddCommand("info".to_owned()),
        ],
        keys: vec![Rule::Pattern(prefix.to_owned())],
        channels: vec![Rule::Channel(prefix.to_owned())],
        databases: Some("db=0".to_owned()),
        ..User::default()
    }
}

#[rstest]
#[case::prefix(USER, "portfolio_cache:*")]
#[case::literal_glob_characters(r"worker[*]?\cache", r"worker\[\*\]\?\\cache:*")]
fn access_rules_limit_keys_and_channels_to_the_literal_share_prefix(#[case] user: &str, #[case] pattern: &str) {
    assert_eq!(rules(user, &SecretString::from(PASSWORD)), acl_readback(pattern), "ACL GETUSER rules for {user}");
}

#[rstest]
#[case::matching(true, Some, None)]
#[case::without_database_grants(true, |rules: User| Some(User { databases: None, ..rules }), None)]
#[case::absent(true, |_| None, Some(Access::Set))]
#[case::deleted(false, Some, Some(Access::Delete))]
#[case::already_deleted(false, |_| None, None)]
#[case::disabled_but_still_present(false, |rules: User| Some(User { flags: vec![Rule::Off], ..rules }), Some(Access::Delete))]
#[case::disabled(true, |rules: User| Some(User { flags: vec![Rule::Off], ..rules }), Some(Access::Set))]
#[case::password_added(true, |rules: User| Some(User {
    passwords: rules.passwords.into_iter().chain([Rule::AddHashedPass("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_owned())]).collect(),
    ..rules
}), Some(Access::Set))]
#[case::global_command_restored(true, |rules: User| Some(User {
    commands: rules.commands.into_iter().filter(|rule| rule != &Rule::RemoveCommand("scan".to_owned())).collect(),
    ..rules
}), Some(Access::Set))]
#[case::foreign_key_prefix(true, |rules: User| Some(User { keys: vec![Rule::Pattern("shop_cache:*".to_owned())], ..rules }), Some(Access::Set))]
#[case::foreign_channel_prefix(true, |rules: User| Some(User { channels: vec![Rule::Channel("shop_cache:*".to_owned())], ..rules }), Some(Access::Set))]
#[case::more_databases(true, |rules: User| Some(User { databases: Some("alldbs".to_owned()), ..rules }), Some(Access::Set))]
#[case::role_added(true, |rules: User| Some(User { roles: vec!["operator".to_owned()], ..rules }), Some(Access::Set))]
#[case::administrator_requested(true, |_| None, None, "default")]
#[case::administrator_outside_the_declaration(false, Some, None, "default")]
fn reconciliation_repairs_drift_and_retires_unrequested_users(
    #[case] requested: bool,
    #[case] observed: fn(User) -> Option<User>,
    #[case] expected: Option<Access>,
    #[case(default(USER))] user: &str,
) {
    let password = SecretString::from(PASSWORD);
    let held = observed(acl_readback("portfolio_cache:*"));
    let wanted = requested.then_some(&password);
    assert_eq!(plan(user, wanted, held.as_ref()), expected.map(|access| Change { user: user.to_owned(), access }), "{user} {held:?}");
}
