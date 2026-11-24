# A systemd host of the Fedora family for open row [160]: systemd as PID 1, dbus, PAM, and systemd-pam for lingering, and one user who runs any
# command as root through `sudo -n` with no password, as the supervisor driver runs a system unit's commands (decision 418).
# The family's container images mask `systemd-logind`, which lingering needs, and hold `/etc/shadow` at mode 0000, which fails the PAM account
# check of a user's manager with status 224 in a container, where mode 0400 passes it (trial [20]).
ARG BASE
FROM ${BASE}
RUN dnf install --assumeyes --setopt=install_weak_deps=False systemd systemd-pam dbus pam shadow-utils sudo \
 && dnf clean all \
 && systemctl unmask systemd-logind.service \
 && useradd --create-home zirbana-trial \
 && chmod 0400 /etc/shadow \
 && echo 'zirbana-trial ALL=(ALL:ALL) NOPASSWD: ALL' > /etc/sudoers.d/zirbana-trial \
 && chmod 0440 /etc/sudoers.d/zirbana-trial
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/lib/systemd/systemd"]
