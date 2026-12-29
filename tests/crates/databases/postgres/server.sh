#!/usr/bin/env bash
set -meuo pipefail
name=zirbana-tests.$NEXTEST_RUN_ID.postgres
image=$(sed -n 's/^postgres *= *"\(.*\)"$/\1/p' crates/infrastructure/placement/images.toml)
{ tail --pid="$PPID" -f /dev/null; docker rm --force --volumes "$name"; } </dev/null &>/dev/null &
docker run --detach --name "$name" --publish 127.0.0.1::5432 --shm-size 1g --tmpfs /var/lib/postgresql:size=6g \
    --env POSTGRES_PASSWORD=zirbana-trial --env POSTGRES_INITDB_ARGS=--no-sync "$image" \
    postgres -c 'listen_addresses=*' -c max_connections=1000 -c fsync=off -c full_page_writes=off >/dev/null
timeout 60 bash -c 'until docker exec "$0" pg_isready --quiet --host 127.0.0.1 --username postgres; do sleep 0.1; done' "$name"
address=$(docker port "$name" 5432/tcp)
echo "ZIRBANA_TESTS_POSTGRES=${address##*:}" >>"$NEXTEST_ENV"
