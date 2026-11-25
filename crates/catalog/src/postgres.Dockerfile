# The PostgreSQL member's image (decisions 201, 443, 482, and 524): `postgres:19` from ECR Public at the digest `postgres.pin` names as `base`
# and PGDG's packages at the versions below, built by one `Control.Solve` of BuildKit to one digest under the pin's `SOURCE_DATE_EPOCH`,
# `rewrite-timestamp`, and OCI media types. A queue is the work schema's SQL and no extension, so the image holds no pgmq.
ARG BASE
FROM ${BASE}

# Debian comes from the dated snapshot the base names in a comment of its own sources, so a newer base moves it, and PGDG from its archive,
# which keeps every version it published, each package and each PGDG dependency named at its version: pg_partman 5.5.1, an extension a
# request creates with no worker preloaded (decision 318), pgvector, PostGIS, pg_textsearch (decision 444), PgBouncer (decision 269), and
# pgBackRest 2.60.1 (decision 356). The archive answers HTTPS alone, so the snapshot's `ca-certificates` comes first. The five files a run
# writes with its own times and the package lists leave in the same step.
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

