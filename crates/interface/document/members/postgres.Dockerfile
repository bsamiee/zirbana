ARG BASE
ARG TOOLCHAIN

FROM --platform=$BUILDPLATFORM ${TOOLCHAIN} AS pgschema
ARG TARGETOS
ARG TARGETARCH
ADD --checksum=1b7eaf2827c84bb3e20679c6bab0c1116bf4e962 https://github.com/pgplex/pgschema.git#v2.0.0 /src
WORKDIR /src
RUN --mount=type=cache,target=/go/pkg/mod --mount=type=cache,target=/root/.cache/go-build set -eux; \
    sed -i 's/^\tcase 18:$/\tcase 19:\n\t\treturn "19.0.0", nil\n\tcase 18:/' internal/postgres/embedded.go; \
    grep -q 'case 19:' internal/postgres/embedded.go; \
    CGO_ENABLED=0 GOOS="$TARGETOS" GOARCH="$TARGETARCH" GOTOOLCHAIN=local GOFLAGS=-buildvcs=false \
        go build -trimpath -ldflags='-s -w -X github.com/pgplex/pgschema/cmd.GitCommit=1b7eaf2827c84bb3e20679c6bab0c1116bf4e962' -o /pgschema .

FROM ${BASE}

RUN set -eux; \
    sed -i -e '/^URIs: http:\/\/deb\.debian\.org/d' -e 's|^# \(http://snapshot\.debian\.org/.*\)$|URIs: \1\nCheck-Valid-Until: no|' /etc/apt/sources.list.d/debian.sources; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates; \
    echo 'deb [ signed-by=/usr/local/share/keyrings/postgres.gpg.asc ] https://apt-archive.postgresql.org/pub/repos/apt trixie-pgdg-archive main' > /etc/apt/sources.list.d/pgdg.list; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        postgresql-19-partman=5.5.1-1.pgdg13+1 \
        postgresql-19-pgvector=0.8.7-1.pgdg13+2 \
        postgresql-19-postgis-3=3.7.0+dfsg-1.pgdg13+2 \
        postgresql-19-pg-textsearch=1.6.0-1.pgdg13+1 \
        pgbouncer=1.26.1-1.pgdg13+1 \
        pgbackrest=2.60.1-1.pgdg13+1 \
        postgresql-19-postgis-3-scripts=3.7.0+dfsg-1.pgdg13+2 \
        python3-psycopg2=2.9.10-1.pgdg130+2 \
        gdal-data=3.13.3+dfsg-2.pgdg13+1 \
        gdal-plugins=3.13.3+dfsg-2.pgdg13+1 \
        libgdal39=3.13.3+dfsg-2.pgdg13+1 \
        libgeos3.15.0=3.15.0-2.pgdg13+1 \
        libgeos-c1t64=3.15.0-2.pgdg13+1 \
        libproj25=9.9.0-1.pgdg13+1 \
        proj-data=9.9.0-1.pgdg13+1 \
        libsfcgal2=2.3.0-1.pgdg13+1; \
    rm -rf /var/lib/apt/lists/* /var/log/apt/* /var/log/dpkg.log /var/log/alternatives.log /var/cache/ldconfig/aux-cache

COPY --from=pgschema /pgschema /usr/local/bin/pgschema
