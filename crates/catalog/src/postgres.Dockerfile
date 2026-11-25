# The PostgreSQL member's image (decisions 201, 443, and 482): the pinned `postgres:19`, PGDG's packages at the versions below, and pgmq's
# files, built through Docker's quiet `/build` to one digest under `SOURCE_DATE_EPOCH`, `rewrite-timestamp`, and OCI media types.

# pgmq is SQL alone and PGDG builds no package of it for 19 (decision 323): its tag's tree, fetched by Git and refused where the tag's commit
# is another.
FROM scratch AS pgmq
ADD https://github.com/pgmq/pgmq.git?ref=v1.13.2&checksum=51468f6ba2afeb4a4a9a67e9a532f37b590a0929 /

FROM postgres:19@sha256:aaa10f7ba7328b4a221a6c3184d83eef885bd16bf1f6de864757863156b0a4d1

# Debian comes from the dated snapshot the base names in a comment of its own sources, so a newer base moves it, and PGDG from its archive,
# which keeps every version it published, each package and each PGDG dependency named at its version: pg_partman 5.5.1 (decision 318),
# pgvector, PostGIS, pg_textsearch (decision 444), PgBouncer (decision 269), and pgBackRest 2.60.1 (decision 356). The archive answers HTTPS
# alone, so the snapshot's `ca-certificates` comes first. The five files a run writes with its own times and the package lists leave in the
# same step.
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

COPY --from=pgmq /pgmq-extension/pgmq.control /usr/share/postgresql/19/extension/
COPY --from=pgmq /pgmq-extension/sql/pgmq.sql /usr/share/postgresql/19/extension/pgmq--1.13.2.sql
COPY --from=pgmq /pgmq-extension/sql/pgmq--*--*.sql /usr/share/postgresql/19/extension/
