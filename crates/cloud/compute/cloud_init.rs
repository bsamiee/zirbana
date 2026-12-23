// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn user_data(user: &str, public_key: &str) -> String {
    let settings = serde_json::json!({
        "disable_root": user != "root",
        "users": [{
            "name": user,
            "lock_passwd": true,
            "sudo": "ALL=(ALL) NOPASSWD:ALL",
            "ssh_authorized_keys": [public_key]
        }]
    });
    format!("#cloud-config\n{settings}\n")
}
