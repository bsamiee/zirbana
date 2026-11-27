ARG BASE
FROM ${BASE}
RUN apt-get update \
 && apt-get install --yes --no-install-recommends systemd dbus libpam-systemd sudo \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home zirbana-trial \
 && echo 'zirbana-trial ALL=(ALL:ALL) NOPASSWD: ALL' > /etc/sudoers.d/zirbana-trial \
 && chmod 0440 /etc/sudoers.d/zirbana-trial
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/lib/systemd/systemd"]
