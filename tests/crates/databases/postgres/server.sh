#!/usr/bin/env bash
docker run --detach --name "$0" --publish 127.0.0.1::5432 --shm-size 1g --tmpfs /var/lib/postgresql:size=6g \
    --env POSTGRES_PASSWORD="$1" --env POSTGRES_INITDB_ARGS=--no-sync "$2" \
    postgres -c 'listen_addresses=*' -c max_connections=1000 -c fsync=off -c full_page_writes=off >/dev/null
docker logs --follow "$0" </dev/null &>/tmp/zirbana-tests.postgres.log &
timeout 60 bash -c 'until docker exec "$0" pg_isready --quiet --host 127.0.0.1 --username postgres; do sleep 0.1; done' "$0" || {
    docker logs --tail 50 "$0" >&2
    exit 1
}
docker port "$0" 5432/tcp
