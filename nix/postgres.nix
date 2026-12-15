{ lib, ... }:
{
  # --- [OUTPUTS] --------------------------------------------------------------------------

  perSystem =
    { pkgs, system, ... }:
    lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
      packages.postgres-image =
        let
          pin = lib.pipe ../crates/interface/document/members/postgres.rs [
            builtins.readFile
            (lib.splitString "\n")
            (map (builtins.match ''.*const PIN: &str = "([^"]+):([0-9]+)@sha256:[0-9a-f]+";''))
            (lib.findFirst lib.isList (throw "members/postgres.rs states no PIN"))
          ];
          major = builtins.elemAt pin 1;
          postgresql = pkgs."postgresql_${major}";
          server = postgresql.withPackages (extensions: [
            extensions.pg_partman
            extensions.pg_textsearch
            extensions.pgvector
            ((extensions.postgis.override { withSfcgal = true; }).overrideAttrs (previous: {
              version = "3.7.0";
              src = previous.src.override { hash = "sha256-38bL4TdzciqOtwCH3Lbxuz9ZTb6qEmLBrDXujgJ/A5s="; };
              buildInputs = previous.buildInputs ++ [ pkgs.gmp ];
              doCheck = false;
            }))
          ]);
          pgschema = (pkgs.pgschema.override { inherit postgresql; }).overrideAttrs (previous: {
            version = "2.0.1";
            src = previous.src.override { hash = "sha256-RUi9sRAqtmTpqTYPOwc7AY5MO8dV43t9kcVvYgL8p2c="; };
            patches = [ ./pgschema-postgres-19.patch ];
            doCheck = false;
          });
          pgbackrest = pkgs.pgbackrest.overrideAttrs (final: previous: {
            version = "2.60.1";
            src = pkgs.fetchurl {
              url = "https://github.com/pgbackrest/pgbackrest/releases/download/release/${final.version}/pgbackrest-${final.version}.tar.gz";
              hash = "sha256-xtgZD+6YLw/r3SylyhEvg7SwkF75lJ6c9kpGpswTgCY=";
            };
            mesonFlags = (previous.mesonFlags or [ ]) ++ [ (lib.mesonEnable "libsystemd" false) ];
          });
          locales = pkgs.glibcLocales.override { allLocales = false; };
        in
        pkgs.dockerTools.streamLayeredImage {
          name = builtins.head pin;
          tag = major;
          fromImage = pkgs.dockerTools.pullImage {
            imageName = "public.ecr.aws/docker/library/postgres";
            imageDigest = "sha256:4ea94de574c17f0372722806c949757050fbb1cd7648410fe45d6bba275cc00e";
            finalImageTag = major;
            hash =
              {
                x86_64-linux = "sha256-d4rN++impd/ph2cigF0R4ulVXbIyA2f9XYVjZeVb85o=";
                aarch64-linux = "sha256-vAMQ0SOQJ/ypAMj2+zX54n/o9W0WwA4Fx8PpAGOYYfA=";
              }
              .${system};
          };
          config = {
            Entrypoint = [ "docker-entrypoint.sh" ];
            Cmd = [ "postgres" ];
            StopSignal = "SIGINT";
            ExposedPorts."5432/tcp" = { };
            Volumes."/var/lib/postgresql" = { };
            Env = [
              "PATH=${
                lib.makeBinPath [
                  server
                  pgschema
                  pkgs.pgbouncer
                  pgbackrest
                ]
              }:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
              "PG_VERSION=${postgresql.version}"
              "LOCALE_ARCHIVE=${locales}/lib/locale/locale-archive"
            ];
          };
        };
    };
}
