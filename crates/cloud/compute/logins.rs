use core::num::NonZero;

use serde_json::json;
use zirbana_accounts::http::omit_nulls;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyAuthority {
    Guest,
    Machine,
    Shared,
    Account(Option<String>),
}

#[derive(Debug, Clone, Copy)]
pub struct LoginKey<'key> {
    pub user: &'key str,
    pub public: &'key str,
}

impl LoginKey<'_> {
    pub fn user_data(&self, port: Option<NonZero<u16>>) -> String {
        let settings = omit_nulls(json!({
            "disable_root": self.user != "root",
            "users": [{
                "name": self.user,
                "groups": [self.user],
                "primary_group": self.user,
                "lock_passwd": true,
                "sudo": "ALL=(ALL) NOPASSWD:ALL",
                "ssh_authorized_keys": [self.public]
            }],
            "runcmd": port.map(|port| [ssh_port_script(port)]),
        }));
        format!("#cloud-config\n{settings}\n")
    }
}

#[derive(Debug, Clone, Copy)]
pub enum KeyChange<'key> {
    Authorize(LoginKey<'key>),
    Revoke(LoginKey<'key>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn ssh_port_script(port: NonZero<u16>) -> String {
    format!(
        r"echo '(allow sshd_t port_type (tcp_socket (name_bind)))' > /run/sshd-port.cil
semodule -i /run/sshd-port.cil
firewall-cmd --permanent --service=ssh --add-port={port}/tcp
firewall-cmd --reload
test -e /etc/ssh/sshd_config || cp /usr/etc/ssh/sshd_config /etc/ssh/
sed -i '/^\s*port\b/Id' /etc/ssh/sshd_config /etc/ssh/sshd_config.d/*.conf
sed -i '1i Port {port}' /etc/ssh/sshd_config
systemctl daemon-reload
systemctl try-restart 'ssh.s*' 'sshd.s*'"
    )
}
