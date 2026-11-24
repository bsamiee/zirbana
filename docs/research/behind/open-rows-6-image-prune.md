# Peers: removing release images no container runs

Read 2026-11-24 from each project's newest release, source pinned by commit.

| Peer    | Release  | Date       | Commit                                |
| :------ | :------- | :--------- | :------------------------------------ |
| Kamal   | v2.12.0  | 2026-06-18 | `basecamp/kamal@bdefb89`              |
| Coolify | v4.7.6   | 2026-11-19 | `coollabsio/coolify@b7cbdb4`          |
| Dokku   | v0.38.34 | 2026-10-30 | `dokku/dokku@fe93f24`                 |
| Dokploy | v0.31.4  | 2026-11-17 | `Dokploy/dokploy@37b3476`             |
| Uncloud | v0.22.0  | 2026-11-06 | `psviderski/uncloud@d1d496c`          |

## 1. What a person sees by default

| Peer    | Default behavior                                                                                                                                                                  | Setting that changes it                                                                              |
| :------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------- |
| Kamal   | At the end of each `kamal deploy`, stopped containers of the service beyond the newest 5 are removed, then every service image no container (running or stopped) uses, except `:latest` | `retain_containers` in `deploy.yml` (minimum 1); `kamal prune containers --retain N` for one run      |
| Coolify | Daily at midnight (`0 0 * * *`), unconditionally, each application keeps its in-use images plus the 2 newest unused ones; every other unused image on the server is removed too  | `docker_images_to_keep` per application (0-100), `disable_application_image_retention`, `force_docker_cleanup`, `docker_cleanup_frequency`, `docker_cleanup_threshold` (80) |
| Dokku   | At the start of each git deploy every image of the app no container uses is pruned; after a deploy, each replaced container and its image are removed by `ps:retire` (every 5 min) once `wait-to-retire` (60 s) passes. No prior release image is kept | `builder:set <app> skip-cleanup true` (or `--global`, or `DOKKU_SKIP_CLEANUP`); see 4.4 for its reach |
| Dokploy | Daily at 23:50 (`50 23 * * *`), `docker image prune --all --force` plus container, builder, and system prune: every image no container uses goes, its own and others'              | `enableDockerCleanup` per server and for the web server                                              |
| Uncloud | Nothing is removed automatically; images stay until `uc image rm`                                                                                                                 | none                                                                                                 |

## 2. Kamal (`basecamp/kamal@bdefb89`, v2.12.0)

### 2.1 Commands

| Command                 | What it removes                                                                                         | Source                                         |
| :---------------------- | :------------------------------------------------------------------------------------------------------ | :--------------------------------------------- |
| `kamal prune all`       | `containers` then `images`, under the deploy lock                                                       | `lib/kamal/cli/prune.rb:2-8`                   |
| `kamal prune images`    | Dangling images with the service label, then tagged service images no container uses                   | `lib/kamal/cli/prune.rb:10-19`                 |
| `kamal prune containers`| Stopped (`created`, `exited`, `dead`) containers of the service beyond the newest `retain`             | `lib/kamal/cli/prune.rb:21-33`                 |

- `--retain` defaults to `nil`, and the command falls back to `KAMAL.config.retain_containers`, refusing values below 1 (`lib/kamal/cli/prune.rb:22-25`)
- `retain_containers` defaults to 5 (`lib/kamal/configuration.rb:216-218`), validated `>= 1` (`lib/kamal/configuration.rb:377-378`)
- The configuration docs say it sets "How many old containers and images we retain, defaults to 5" (`lib/kamal/configuration/docs/configuration.yml:137-140`)

### 2.2 Exact Docker commands (`lib/kamal/commands/prune.rb`)

1. Dangling: `docker image prune --force --filter label=service=<service>` (line 6). Without `--all` this removes untagged images only.
2. Tagged: `docker image ls --filter label=service=<service> --format '{{.ID}} {{.Repository}}:{{.Tag}}' | grep -v -w "<active list>" | while read image tag; do docker rmi $tag; done` (lines 9-14).
3. The active list is every `{{.Image}}` of `docker container ls -a --filter label=service=<service>` (running and stopped), plus `<repository>:latest[-<destination>]` and `<repository>:<none>` (lines 28-33; `latest_tag` at `lib/kamal/configuration.rb:200-206`).
4. Containers: `docker ps -q -a --filter label=service=<service> --filter status=created --filter status=exited --filter status=dead | tail -n +<retain+1> | while read container_id; do docker rm $container_id; done` (lines 16-26).

- Image retention follows container retention: an image stays while any container of the service, stopped included, references it. The count applies to the whole service on a host, across roles (filter is `label=service=` alone, line 35-37).

### 2.3 Deploy runs prune

- `kamal deploy` prints "Prune old containers and images..." and invokes `kamal:cli:prune:all` after `app:boot`, inside the lock (`lib/kamal/cli/main.rb:47-48`)
- `kamal redeploy` is described as deploying "without bootstrapping servers, starting kamal-proxy and pruning" (`lib/kamal/cli/main.rb:56`)
- Boot stops the old version's container rather than removing it (`lib/kamal/cli/app/boot.rb:29-31,70-71`), so the retained stopped containers keep their images
- `kamal rollback <version>` boots only a version whose container still exists (`lib/kamal/cli/main.rb:97`); the 5 retained containers are the rollback window

## 3. Coolify (`coollabsio/coolify@b7cbdb4`, v4.7.6)

### 3.1 Server settings and defaults

| Setting                                | Default        | Source                                                                                                  |
| :------------------------------------- | :------------- | :------------------------------------------------------------------------------------------------------ |
| `force_docker_cleanup`                 | `true`         | `database/migrations/2024_09_06_062534_change_server_cleanup_to_forced.php:16`; `database/schema/testing-schema.sql:670` |
| `docker_cleanup_frequency`             | `0 0 * * *`    | `database/migrations/2024_09_07_185402_change_cleanup_schedule.php:16`; `testing-schema.sql:671`         |
| `docker_cleanup_threshold` (disk %)    | `80`           | `database/migrations/2024_08_09_215659_add_server_cleanup_fields_to_server_settings_table.php:22`; `testing-schema.sql:672` |
| `delete_unused_volumes`                | `false`        | `database/migrations/2024_09_22_165240_...servers_settings_table.php:12`; `testing-schema.sql:674`       |
| `delete_unused_networks`               | `false`        | same migration line 13; `testing-schema.sql:675`                                                         |
| `disable_application_image_retention`  | `false`        | `database/migrations/2025_12_05_100000_...server_settings.php:13`; `testing-schema.sql:687`             |
| `docker_images_to_keep` (per app)      | `2`            | `database/migrations/2025_12_05_000000_...application_settings.php:13`; `testing-schema.sql:115`         |

- The scheduler reads `docker_cleanup_frequency` with fallback `0 * * * *` when the setting is absent (`app/Jobs/ScheduledJobManager.php:697`), and passes `delete_unused_volumes`/`delete_unused_networks` (lines 723-724)
- API bounds `docker_images_to_keep` to 0-100 (`app/Http/Controllers/Api/ApplicationsController.php:491`)

### 3.2 When cleanup runs (`app/Jobs/DockerCleanupJob.php`)

- Manual or `force_docker_cleanup`: cleanup runs regardless of disk usage (lines 120-141)
- Disk usage unreadable: cleanup runs (lines 143-163)
- Otherwise only at or above `docker_cleanup_threshold` (lines 165-200)
- After an application, service, or database stop, a cleanup is queued 60 s later only if none ran in the last hour, and it runs only above the threshold (`app/Actions/Server/CleanupDocker.php:38,44,120-127`; callers `app/Actions/Application/StopApplication.php:69`, `app/Actions/Service/StopService.php:68`, `app/Actions/Database/StopDatabase.php:51`)
- No cleanup call was found in `app/Jobs/ApplicationDeploymentJob.php`: deploys do not prune

### 3.3 What one cleanup does (`app/Actions/Server/CleanupDocker.php`)

1. Application images (lines 337-435): lists `docker ps -a` images (running and stopped, line 352) and `docker images` with `CreatedAt` (line 357). Per repository of each application (`docker_registry_image_name` or the app UUID, line 387):
   - tags a container uses stay (line 399)
   - `pr-*` tags are always queued for removal (line 404, 419)
   - the remaining regular tags sort by `CreatedAt` descending; the newest `docker_images_to_keep` stay, the rest go (lines 409-420); `disable_application_image_retention` makes that count 0 (line 386)
   - `*-build` tags go unless they match a kept tag (lines 405, 416, 421)
   - an application with a queued or running deployment is skipped (lines 373-384)
   - removal: `docker rmi '<ref>' ... 2>/dev/null || true`, 100 refs per command (lines 441-446)
2. Stopped containers labelled `coolify.managed=true` except proxy, database, application, service (lines 255-260)
3. Generic image prune (lines 284-330): `docker image prune -f`, then every tagged or digest image not of an application repository, not the current helper, and without label `coolify.managed=true` is passed to `docker rmi` (line 325-327). This removes unused images on the server that Coolify did not create.
4. `docker builder prune -af` and `docker buildx prune --builder coolify-railpack -af`, skipped while a deployment is queued or running (lines 196-206)
5. Old Coolify helper, realtime, and sentinel images (lines 268-276)
6. `docker volume prune -af` only if `delete_unused_volumes`; `docker network prune -f` only if `delete_unused_networks` (lines 210-216)

- Comment at line 178 states the intent: "Clean up old application images while preserving N most recent for rollback"
- `app/Jobs/ImageRescanJob.php:540-548` uses the same `docker_images_to_keep ?? 2` to decide which finished deployments still offer rollback

## 4. Dokku (`dokku/dokku@fe93f24`, v0.38.34)

### 4.1 Cleanup at the start of each git deploy

- `dokku_receive` ("receives an app kicks off deploy process") calls `docker_cleanup "$APP"` before `dokku_build` (`plugins/common/functions:769-785`); `plugins/git/functions:56` calls `dokku_receive`
- `docker_cleanup` runs `common --quiet docker-cleanup "$APP" "$FORCE_CLEANUP"` (`plugins/common/functions:787-793`), dispatched to `common.DockerCleanup` (`plugins/common/src/common/common.go:50-56`)

`DockerCleanup` (`plugins/common/docker.go:389-436`):

| Step | Docker call                                                                                                  | Source                          |
| :--- | :----------------------------------------------------------------------------------------------------------- | :------------------------------ |
| 1    | Skip unless forced when `builder` property `skip-cleanup` is `true` (app or `--global`) or `DOKKU_SKIP_CLEANUP=true` | `docker.go:391-408`             |
| 2    | `docker container rm` of containers `status=exited` and `status=dead` with labels `dokku` and `com.dokku.app-name=<app>` | `docker.go:415-422`, `645-655`  |
| 3    | `docker image rm` of `dangling=true` images with `label=com.dokku.app-name=<app>`                           | `docker.go:424-428`, `545-551`  |
| 4    | `docker image prune --all --force --filter label=com.dokku.app-name=<app>`                                 | `docker.go:430-433`, `657-670`  |

- Step 4 removes every image of the app that no container (running or stopped) uses; it runs only with an app name, not for `--global`
- `DOKKU_CONTAINER_LABEL=dokku` (`dokku:64`)
- `dokku cleanup [<app>]` forces the same cleanup, `--global` when no app is given (`plugins/00_dokku-standard/subcommands/cleanup:6-19`)
- `apps:destroy` forces cleanup then triggers `scheduler-retire` (`plugins/apps/functions.go:102-110`)

### 4.2 Retirement after a deploy (scheduler-docker-local)

1. Each replaced container is registered as retired with a deadline of now + `wait-to-retire` (`plugins/scheduler-docker-local/bin/scheduler-deploy-process-container:109-111`)
2. Its image ID is registered as a dead image too, unless another live container of the app uses it; alternate tags are registered unless they are the app's `source-image` (`plugins/scheduler-docker-local/scheduler-register-retired:16-37`)
3. `ps:retire` runs `scheduler-retire`, which removes aged-out containers (`docker container rm --force`) then aged-out images (`docker image remove <id>`) (`plugins/scheduler-docker-local/scheduler-retire:7-14`; `internal-functions:130-179`, `181-263`)
4. A systemd timer `OnCalendar=*:0/5` or a cron line `*/5 * * * *` runs `dokku ps:retire` (`plugins/scheduler-docker-local/install:43-53,60-65`)

- `wait-to-retire` defaults to 60 s (`plugins/checks/internal-functions:24-35`; `docs/deployment/zero-downtime-deploys.md:29-40`); set with `dokku checks:set <app> wait-to-retire N`
- The app image is `<repo>:latest` unless a tag is given (`plugins/common/functions:369-386`), so each deploy re-points `latest` and the previous image becomes the dead image

### 4.3 Rollback

- No `ps:rollback` command exists: `rollback` appears only in `plugins/scheduler-k3s/*`, `plugins/certs/help-functions`, and two docs (search of the tree at `fe93f24`)
- Docs: "On hosts where image rebuilds are expensive or where operators want to retain prior images for manual rollback, this cleanup can be disabled per-app or globally via the `skip-cleanup` property" (`docs/deployment/builders/builder-management.md:85-105`)

### 4.4 Reach of `skip-cleanup`

- `skip-cleanup` is read only in `DockerCleanup` (`plugins/common/docker.go:394-404`; `plugins/builder/triggers.go:117-119`)
- Image registration in `scheduler-register-retired` checks `DOKKU_SKIP_IMAGE_RETIRE` and `DOKKU_SKIP_IMAGE_CLEANUP_REGISTRATION` instead, which only `plugins/app-json/functions.go:130` and `plugins/builder-herokuish/builder-build:56` set for their own helper containers
- Unverified: whether `skip-cleanup true` keeps the prior release image as the docs say, since by the code read `ps:retire` still removes the replaced container's image. A deploy, `ps:retire` after 60 s, and `docker image ls` on a Dokku host with `skip-cleanup true` settles it.

## 5. Dokploy (`Dokploy/dokploy@37b3476`, v0.31.4)

- Commands: containers `docker container prune --force`, images `docker image prune --all --force`, volumes `docker volume prune --all --force`, builders `docker builder prune --all --force`, system `docker system prune --all --force`; container and system prune are skipped while `dokploy-traefik` is stopped (`packages/server/src/utils/docker/utils.ts:187-202`)
- `cleanupAll` runs all of them except volumes (`packages/server/src/utils/docker/utils.ts:376-400`)
- Schedule `CLEANUP_CRON_JOB = "50 23 * * *"` (`packages/server/src/constants/index.ts:20`), set up for the web server and for each remote server with `enableDockerCleanup` (`packages/server/src/utils/backups/index.ts:23-65`; `apps/dokploy/server/utils/docker-cleanup.ts:10-39`)
- `enableDockerCleanup` defaults to `true` for the web server (`packages/server/src/db/schema/web-server-settings.ts:28`); the server column defaults to `false` (`packages/server/src/db/schema/server.ts:45`) but the create and update schemas default it to `true` (`server.ts:159-199`) and the server form starts checked (`apps/dokploy/components/dashboard/settings/servers/handle-servers.tsx:60,100`)
- No retention count: the image prune keeps only images a container uses
- Rollback images are tagged `<appName>:v<version>` (`packages/server/src/services/rollbacks.ts:49`) and an application has a `rollbackRegistry` (lines 71-79); removing a rollback runs `docker image rm <image> --force` (lines 122-130)
- Unverified: whether rollback images survive the nightly `image prune --all` only because they are pushed to `rollbackRegistry`. Reading the rollback deploy path in `packages/server/src/utils/builders/` settles it.

## 6. Uncloud (`psviderski/uncloud@d1d496c`, v0.22.0)

- No automatic image removal: the only callers of image removal are `uc image rm` (`cmd/uc/image/rm.go:25-28`, `cmd/uc/image/rm_plan.go:120`) and the temporary push tag of `uc image push` (`pkg/client/image.go:383-387`)
- Machine-side removal refuses an image any running or stopped container uses, even with force (`internal/machine/docker/image.go:17-29`)
- Deploys remove replaced containers (`pkg/client/deploy/strategy.go:212,282,353,416,433`) but leave their images

## 7. Summary of approaches

| Peer    | Trigger                         | Unit counted     | Default kept beyond in-use        | Touches images it did not create |
| :------ | :------------------------------ | :--------------- | :-------------------------------- | :------------------------------- |
| Kamal   | every `deploy`, manual `prune`  | stopped containers per service per host | 5 (via stopped containers) + `:latest` | no (service label filter)        |
| Coolify | daily cron, forced              | images per app repository | 2 newest unused                   | yes (generic `docker rmi` sweep) |
| Dokku   | deploy start, `ps:retire` every 5 min | none        | 0                                 | no (`com.dokku.app-name` label)  |
| Dokploy | daily cron                      | none             | 0                                 | yes (`image prune --all`, `system prune --all`) |
| Uncloud | never                           | n/a              | all                               | n/a                              |
