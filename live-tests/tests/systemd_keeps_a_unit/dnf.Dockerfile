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
