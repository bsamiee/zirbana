use core::num::NonZero;

use rstest::rstest;
use secrecy::SecretString;
use url::{Host, ParseError};
use zirbana_postgres::connection::{Connection, Tls};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::public_roots_by_name(Tls::PublicRoots, "db.example", "sslmode=verify-full&sslrootcert=system")]
#[case::public_roots_by_address(Tls::PublicRoots, "203.0.113.5", "sslmode=verify-full&sslrootcert=system")]
#[case::authority_of_many_by_name(Tls::Authority(String::new()), "db.example", "sslmode=verify-full&sslrootcert=/run/root%20%26%20co.pem")]
#[case::authority_of_many_by_address(Tls::Authority(String::new()), "[2001:db8::5]", "sslmode=verify-full&sslrootcert=/run/root%20%26%20co.pem")]
#[case::authority_of_the_server_by_name(Tls::Server(String::new()), "db.example", "sslmode=verify-ca&sslrootcert=/run/root%20%26%20co.pem")]
#[case::authority_of_the_server_by_address(Tls::Server(String::new()), "203.0.113.5", "sslmode=verify-ca&sslrootcert=/run/root%20%26%20co.pem")]
#[case::no_verification(Tls::Require, "db.example", "sslmode=require")]
fn a_url_says_how_a_client_checks_the_server(#[case] tls: Tls, #[case] host: &str, #[case] parameters: &str) -> Result<(), ParseError> {
    let (host, password) = (Host::parse(host)?, SecretString::from("50%+/@"));
    let connection = Connection { host: &host, port: const { NonZero::new(5433).unwrap() }, tls: &tls, user: "sales%20eu", password: &password, .. };
    assert_eq!(connection.url("/run/root & co.pem")?.as_str(), format!("postgresql://sales%2520eu:50%25%2B%2F%40@{host}:5433/postgres?{parameters}"));
    Ok(())
}
