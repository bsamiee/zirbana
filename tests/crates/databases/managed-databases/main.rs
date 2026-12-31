#![cfg_attr(target_os = "linux", feature(default_field_values))]

// --- [MODULES] -------------------------------------------------------------------------

cfg_select! {
    target_os = "linux" => {
        mod branches;
        mod copies;
        mod endpoints;
        mod host;
        mod offers;
        mod pools;
        mod scenarios;
        mod servers;
    }
    _ => {}
}
