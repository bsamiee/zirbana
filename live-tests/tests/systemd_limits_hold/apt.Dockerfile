# A systemd host of the Debian family for trial [20]: systemd as PID 1, dbus and libpam-systemd for lingering, and one user.
ARG BASE
FROM ${BASE}
RUN apt-get update \
 && apt-get install --yes --no-install-recommends systemd dbus libpam-systemd \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home zirbana-trial
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/lib/systemd/systemd"]
