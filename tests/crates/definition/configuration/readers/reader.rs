fn print(app: &str, form: &str, name: &str, text: &str) {
    print!("{app}\x1F{form}\x1F{}\x1F{text}\x1E", name.replace("r#", ""));
}

macro_rules! read {
    ($app:ident, $entry:ident) => {
        match stringify!($app) {
            "server" => $app::$entry.read(),
            app => $app::$entry.read_from(|name| std::env::var_os(format!("{app}/{name}"))),
        }
    };
}

macro_rules! report {
    ($($app:ident { $($constant:ident $entry:ident $(. $property:ident)?;)* })*) => {$({
        let app = stringify!($app);
        match read!($app, RESOURCES) {
            Ok(found) => {
                $(print(app, "whole", concat!(stringify!($entry) $(, stringify!($property))?), &found.$entry $(.$property)?.to_string());)*
                print(app, "printed", "", &format!("{found:?}"));
            }
            Err(unset) => print(app, "whole refused", "", &unset.to_string()),
        }
        $(match read!($app, $constant) {
            Ok(found) => {
                print(app, "alone", concat!(stringify!($entry) $(, stringify!($property))?), &found $(.$property)?.to_string());
                print(app, "printed", stringify!($entry), &format!("{found:?}"));
            }
            Err(unset) => print(app, "alone refused", stringify!($entry), &unset.to_string()),
        })*
    })*};
}

const _: fn(server::Resources) -> (shared::RelationalDatabase, core::num::NonZero<u16>, bool, i64, shared::Secret) =
    |found| (found.db, found.peer.port, found.sessions.tls, found.retries, found.login.client_secret);
