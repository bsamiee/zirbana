# [MAINTENANCE]

`zirbana-maintenance` installs the security updates of a Linux host, here or over SSH, and restarts it when they need that. It says at each point what comes next, so your program decides when the host may be interrupted, and goes on after a crash of either side.

## [01]-[KEEP_A_HOST_CURRENT]

```toml
[dependencies]
zirbana-maintenance = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`perform` begins the present work once and looks at the host. `next` calculates what follows and touches nothing. Save the maintenance each time around, before the next `perform`.

```rust
use core::time::Duration;

use jiff::Timestamp;
use zirbana_machine::{Machine, MachineError};
use zirbana_maintenance::{Answer, Maintenance, Next, ServiceError};

async fn maintain(connect: impl AsyncFn() -> Result<Machine, MachineError>, save: impl AsyncFn(&Maintenance), mut maintenance: Maintenance) -> Result<Next, ServiceError> {
    loop {
        let answer = match connect().await {
            Ok(machine) => maintenance.perform(&machine).await?,
            Err(_) => Answer::Unreachable,
        };
        maintenance = match maintenance.next(answer, Timestamp::now()) {
            Next::Wait(next) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                next
            }
            Next::Restart { maintenance, .. } => maintenance,
            ended => return Ok(ended),
        };
        save(&maintenance).await;
    }
}
```

Drain the host, then begin with `Maintenance::new(Boot::observe(&machine).await?, Updates::default(), Duration::from_mins(60))`. The last argument is how long one command of the updates may run before systemd ends it.

It works as `root`, or through `sudo` without a password, and needs systemd on the host.

## [02]-[WHAT_FOLLOWS]

| [INDEX] | [NEXT]     | [MEANS]                                                                              |
| :-----: | :--------- | :----------------------------------------------------------------------------------- |
|  [01]   | `Wait`     | Work goes on at the host, or it is on its way back                                   |
|  [02]   | `Restart`  | Updates are in, and `pending` names what needs a restart. The next `perform` does it |
|  [03]   | `Complete` | Every update is in force                                                             |
|  [04]   | `Stopped`  | It ended early, for one of the reasons below                                         |

- Drop the maintenance at `Restart` when the host may not go down now. A later one installs what is new and asks again
- `silent_since` tells since when the host gives no answer. Decide yourself when that is too long
- Saving a maintenance too early does no harm. Work begins in the boot it was decided for, and nowhere else

| [INDEX] | [STOP]        | [REASON]                                               | [NEXT_MAINTENANCE]                                  |
| :-----: | :------------ | :----------------------------------------------------- | :-------------------------------------------------- |
|  [01]   | `Failed`      | One command failed or took too long. It names that one | Repairs the packages and goes on                    |
|  [02]   | `Interrupted` | Host restarted during the updates                      | Same. Give it a later window                        |
|  [03]   | `Ignored`     | No shutdown began within a minute                      | Requests the restart again                          |
|  [04]   | `Kernel`      | It runs another kernel than its boot loader selects    | Installs updates and restarts no more, unless asked |
|  [05]   | `Replaced`    | Another machine answers                                | Needs the `Boot` of that machine                    |

Leave time after `Interrupted`, as an update that takes the host down would do so again at once. After `Kernel`, repair the boot loader and begin a maintenance with `Updates::retries_kernel`. It restarts the host once more for that kernel.

## [03]-[UPDATES]

| [INDEX] | [SYSTEM]                                     | [INSTALLS]                                                                 |
| :-----: | :------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | Debian                                       | Packages from the security archive of the release                          |
|  [02]   | Ubuntu                                       | Packages from the security archive of the release, and those of Ubuntu Pro |
|  [03]   | Fedora, RHEL, AlmaLinux, Rocky, Oracle Linux | Packages with a security advisory                                          |
|  [04]   | CentOS Stream                                | All updates, as its repositories publish no advisories                     |

`supports` answers for a `Distribution` of `zirbana-machine`. For others, `perform` returns an error of the kind `Unsupported`.

- `Updates::packages` are upgraded too where they are installed, from any repository. Use it for software of another supplier, such as `docker-ce`
- `Updates::services` run again afterwards when they ran or had failed before, however the updates end
- Services of this list with a process on replaced code are restarted
- Updates run in the systemd unit `security-updates.service`, whoever is connected. Read their output with `journalctl -u security-updates`
- Another start on the same host joins the run that goes on
- Each run first refreshes the package index and completes what an interrupted `dpkg` or `dnf` left behind
- Held and locked packages, and versions you pinned for a package, stay as they are
- On Debian and Ubuntu, changed settings files keep the version of the host. RPM does the same for files their package marks so
- On Debian and Ubuntu, the updates wait for the system's own daily run
- Old kernels leave by the rules of `apt autoremove`, and DNF removes them itself. No other package goes

## [04]-[RESTARTS]

`System::pending` names what waits for a restart of the host:
- Kernel images written since the boot, when the boot loader selects them or does not say what it selects
- Packages in `/run/reboot-required.pkgs`, or those `dnf needs-restarting -r` listed after the updates
- Services with a process that still runs a program or library that was replaced

`grubby` or the first entry of `/boot/grub/grub.cfg` tells which kernel the boot loader selects. Name a service in `Updates::services` to restart it alone. Where a service leaves its children running when it restarts (`KillMode=process`), as `containerd` does with the containers, its main process alone counts.
