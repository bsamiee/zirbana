// --- [VALUES] --------------------------------------------------------------------------

const _: fn(server::Resources) -> (shared::RelationalDatabase, core::num::NonZero<u16>, bool, i64, shared::Secret) =
    |found| (found.db, found.peer.port, found.sessions.tls, found.retries, found.login.client_secret);

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    ($($app:ident { $($constant:ident $entry:ident $name:literal [$($part:tt)*];)* })*) => {$({
        let app = stringify!($app);
        match read!($app, RESOURCES) {
            Ok(found) => {
                $(print(app, "whole", $name, &found.$entry $($part)*.to_string());)*
                print(app, "printed", "", &format!("{found:?}"));
            }
            Err(unset) => print(app, "whole refused", "", &unset.to_string()),
        }
        $(match read!($app, $constant) {
            Ok(found) => {
                print(app, "alone", $name, &found $($part)*.to_string());
                print(app, "printed", stringify!($entry), &format!("{found:?}"));
            }
            Err(unset) => print(app, "alone refused", stringify!($entry), &unset.to_string()),
        })*
    })*};
}

macro_rules! requests {
    ($($app:ident $constant:ident;)*) => {$({
        let request = $app::$constant.request;
        print(stringify!($app), "fixture", request.key, &format!("[{:?},{},{}]", request.key, request.declaration, request.local.unwrap_or("null")));
    })*};
}
