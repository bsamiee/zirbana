#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod host;
mod machines;

cfg_select! {
    target_os = "linux" => {
        mod accounts;
        mod azure;
        mod fencing;
        mod google;
        mod health;
        mod hostinger;
        mod incus;
        mod inventory;
        mod logins;
        mod offers;
        mod quotas;
        mod suppliers;
    }
    _ => {}
}
