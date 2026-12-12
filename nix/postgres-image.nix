{
  lib,
  pkgs,
}:
let
  pg = pkgs.postgresql_19.withPackages (ps: [
    ps.pg_partman
    ps.pgvector
    (ps.postgis.override { withSfcgal = true; })
    ps.pg_textsearch
  ]);

  # --- [PGSCHEMA] -----------------------------------------------------------------------

  pgschema = pkgs.buildGoModule (finalAttrs: {
    pname = "pgschema";
    version = "2.0.0";
    __structuredAttrs = true;

    src = pkgs.fetchFromGitHub {
      owner = "pgplex";
      repo = "pgschema";
      rev = "1b7eaf2827c84bb3e20679c6bab0c1116bf4e962";
      hash = "sha256-9NSGNBak14UpGlQqYl8hdQaQthxF9GrcIOOeNZ0xkfs=";
    };

    proxyVendor = true;
    vendorHash = "sha256-tHz0R2NWxoecWKML8Q71Z0LZDM9DHH+bTHO3K+ekNG8=";
    env.CGO_ENABLED = "0";

    postPatch = ''
      substituteInPlace internal/postgres/embedded.go \
        --replace-fail $'\tcase 18:\n' $'\tcase 19:\n\t\treturn "19.0.0", nil\n\tcase 18:\n'
    '';

    ldflags = [
      "-s"
      "-w"
      "-X"
      "github.com/pgplex/pgschema/cmd.GitCommit=${finalAttrs.src.rev}"
      "-X"
      "github.com/pgplex/pgschema/internal/postgres.binariesPath=${pg}"
    ];

    doCheck = false;

    meta = {
      description = "Declarative Postgres schema migration CLI patched for PostgreSQL 19";
      homepage = "https://github.com/pgplex/pgschema";
      license = lib.licenses.asl20;
      mainProgram = "pgschema";
      platforms = lib.platforms.linux;
    };
  });

  # --- [RUNTIME] ------------------------------------------------------------------------

  py = pkgs.python315.withPackages (ps: [ ps.psycopg2 ]);

  nss = pkgs.dockerTools.fakeNss.override {
    extraPasswdLines = [ "postgres:x:999:999:postgres:/var/lib/postgresql:/bin/sh" ];
    extraGroupLines = [ "postgres:x:999:" ];
  };

  entrypoint = pkgs.writeShellScript "docker-entrypoint.sh" ''
    set -eu

    if [ "''${1:-}" = "postgres" ]; then
      pgdata="''${PGDATA:-/var/lib/postgresql/data}"
      mkdir -p /var/run/postgresql "$pgdata"
      chmod 775 /var/run/postgresql
      chmod 700 "$pgdata"

      if [ ! -s "$pgdata/PG_VERSION" ]; then
        pwfile=$(mktemp)
        trap 'rm -f "$pwfile"' EXIT
        printf '%s\n' "''${POSTGRES_PASSWORD:?POSTGRES_PASSWORD must be set when initializing PGDATA}" >"$pwfile"
        initdb \
          --username=postgres \
          --auth-host=scram-sha-256 \
          --auth-local=trust \
          --pwfile="$pwfile" \
          -D "$pgdata"
        rm -f "$pwfile"
        trap - EXIT
        printf 'host all all all scram-sha-256\n' >>"$pgdata/pg_hba.conf"
        {
          printf "listen_addresses = '*'\n"
          printf "unix_socket_directories = '/var/run/postgresql'\n"
        } >>"$pgdata/postgresql.conf"
      fi
    fi

    exec "$@"
  '';
in

# --- [IMAGE] ----------------------------------------------------------------------------

pkgs.dockerTools.streamLayeredImage {
  name = "ghcr.io/bsamiee/zirbana-postgres";
  tag = "19";

  contents = [
    pkgs.dockerTools.binSh
    pkgs.dockerTools.usrBinEnv
    pkgs.dockerTools.caCertificates
    pkgs.coreutils
    nss
    pg
    pkgs.pgbouncer
    pkgs.pgbackrest
    pgschema
    py
  ];

  fakeRootCommands = ''
    mkdir -p ./etc/pgbouncer ./var/lib/postgresql/data ./var/run/postgresql ./tmp
    chmod 0755 ./etc/pgbouncer ./var/lib/postgresql
    chmod 0700 ./var/lib/postgresql/data
    chmod 0775 ./var/run/postgresql
    chmod 1777 ./tmp
    chown -R 999:999 ./etc/pgbouncer ./var/lib/postgresql ./var/run/postgresql
  '';

  config = {
    Entrypoint = [ "${entrypoint}" ];
    Cmd = [ "postgres" ];
    User = "999:999";
    ExposedPorts = {
      "5432/tcp" = { };
      "6432/tcp" = { };
    };
    Volumes = {
      "/var/lib/postgresql" = { };
    };
    Env = [
      "PGDATA=/var/lib/postgresql/data"
      "PATH=/bin:/usr/bin"
      "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
    ];
  };

  meta = {
    description = "PostgreSQL 19, PgBouncer, pgBackRest, and pgschema 2.0.0 OCI streaming image";
    platforms = lib.platforms.linux;
  };
}
