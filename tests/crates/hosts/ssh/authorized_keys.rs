use zirbana_ssh::authorized_keys::{AuthorizedKeys, Grant};

use super::key;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_successor_gets_every_login_of_a_key_and_nothing_else_it_appears_in() {
    let [former, successor] = [key(1), key(2)].map(|key| key.public_key().clone());
    let written = |line: &str| line.replace("<former>", &former.to_string()).replace("<next>", &successor.to_string());
    let kept = written("# <former> disabled\ncert-authority <former>\nPrincipals=\"a,b\",CERT-AUTHORITY <former>\n<next> laptop\n");
    let logins = written("<former> laptop\n\tno-pty   <former>\nenvironment=\"LABEL=a \\\"b\\\", cert-authority\",no-pty <former> two words\nno-pty <former>");
    let file = AuthorizedKeys::from(format!("{kept}{logins}").into_bytes());

    let label = br#"environment="LABEL=a \"b\", cert-authority",no-pty"#;
    let grants = [Grant { options: b"", comment: b"laptop" }, Grant { options: b"no-pty", comment: b"" }, Grant { options: label, comment: b"two words" }, Grant { options: b"no-pty", comment: b"" }];
    assert_eq!(file.grants(&former).collect::<Vec<_>>(), grants);

    let succeeded = file.with(&successor, file.grants(&former));
    let added = written("\nno-pty <next>\nenvironment=\"LABEL=a \\\"b\\\", cert-authority\",no-pty <next> two words\n");
    assert_eq!(succeeded, AuthorizedKeys::from(format!("{kept}{logins}{added}").into_bytes()));
    assert_eq!(succeeded.with(&successor, file.grants(&former)), succeeded, "a repeated succession adds nothing");
    assert_eq!(succeeded.without(&former), AuthorizedKeys::from(format!("{kept}{}", added.trim_start()).into_bytes()));
}
