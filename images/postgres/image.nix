{ lib, pkgs }:
let
  postgresql = pkgs.postgresql_19;
  major = lib.versions.major postgresql.version;
  entrypoint = pkgs.fetchurl {
    url = "https://raw.githubusercontent.com/docker-library/postgres/5f4fd2610c1a678ef1bc7ec2962e39f32d895387/docker-entrypoint.sh";
    hash = "sha256-AeoDZS+hzeQp8ocOYnE9jzE3uwPzb/GyUi5QdL39OQU=";
    executable = true;
  };
  server =
    spatial:
    postgresql.withPackages (
      extensions:
      lib.attrValues (
        {
          inherit (extensions)
            age
            anonymizer
            apache_datasketches
            hypopg
            ip4r
            periods
            pg_background
            pg_bigm
            pg_cron
            pg_csv
            pg_hint_plan
            pg_hll
            pg_ivm
            pg_net
            pg_partman
            pg_repack
            pg_roaringbitmap
            pg_safeupdate
            pg_squeeze
            pg_textsearch
            pg_tle
            pg_topn
            pgactive
            pgddl
            pgmq
            pgsodium
            pgsql-http
            pgvector
            pgtap
            plperl
            plpgsql_check
            rum
            system_stats
            tds_fdw
            vectorchord
            wal2json
            ;
          pgaudit = extensions.pgaudit.overrideAttrs (
            final: previous: {
              version = "${major}.0";
              src = previous.src.override {
                tag = final.version;
                hash = "sha256-uSk1tZzj371WAKecWDc/CQVyN2e4TcY3grK+tyhDpZ4=";
              };
            }
          );
          pg_jsonschema =
            pkgs.runCommand "pg_jsonschema-runtime" { nativeBuildInputs = [ pkgs.removeReferencesTo ]; }
              ''
                cp -r ${extensions.pg_jsonschema} "$out"
                chmod u+w "$out/lib"
                remove-references-to -t ${postgresql.dev} "$out/lib/pg_jsonschema.so"
              '';
        }
        // lib.optionalAttrs spatial {
          inherit (extensions) pointcloud pgrouting;
          h3-pg = extensions.h3-pg.overrideAttrs (
            final: previous: {
              version = "4.5.0";
              postPatch = "";
              buildInputs = [ ];
              cmakeFlags = [
                (lib.cmakeFeature "FETCHCONTENT_SOURCE_DIR_H3" (
                  toString (
                    pkgs.fetchFromGitHub {
                      owner = "uber";
                      repo = "h3";
                      tag = "v${final.version}";
                      hash = "sha256-P03A3xuGqc58Al1hD2qrOCKyKEqD/HbrY4RhFQZGs84=";
                    }
                  )
                ))
              ];
              src = previous.src.override {
                owner = "postgis";
                tag = "v${final.version}";
                hash = "sha256-ixOPiRhHSG7Rc7LP9GfLM300IiokHF+tABR/iuKu77U=";
              };
            }
          );
          postgis = (extensions.postgis.override { withSfcgal = true; }).overrideAttrs (previous: {
            version = "3.7.0";
            src = previous.src.override { hash = "sha256-38bL4TdzciqOtwCH3Lbxuz9ZTb6qEmLBrDXujgJ/A5s="; };
            buildInputs = previous.buildInputs ++ [ pkgs.gmp ];
            doCheck = false;
          });
        }
      )
    );
  pgschema = (pkgs.pgschema.override { inherit postgresql; }).overrideAttrs (
    final: previous: {
      version = "2.0.2";
      src = previous.src.override {
        tag = "v${final.version}";
        hash = "sha256-kAhwjeErE+ve7FCNAIIwLHDRSIJory3tKw5yI4TRJ4U=";
      };
      patches = [
        ./pgschema-postgres-19.patch
        ./pgschema.patch
        ./pgschema-index-recovery.patch
      ];
      doCheck = false;
    }
  );
  pgbouncer = pkgs.pgbouncer.overrideAttrs (
    final: _: {
      version = "1.26.2";
      src = pkgs.fetchurl {
        url = "https://www.pgbouncer.org/downloads/files/${final.version}/pgbouncer-${final.version}.tar.gz";
        hash = "sha256-vDxyQRYM2hZI00qJvqMXsqC+XbCidrQjK0qIDWA5Vtc=";
      };
    }
  );
  pgbackrest = pkgs.pgbackrest.overrideAttrs (
    final: previous: {
      version = "2.60.1";
      src = pkgs.fetchurl {
        url = "https://github.com/pgbackrest/pgbackrest/releases/download/release/${final.version}/pgbackrest-${final.version}.tar.gz";
        hash = "sha256-xtgZD+6YLw/r3SylyhEvg7SwkF75lJ6c9kpGpswTgCY=";
      };
      mesonFlags = (previous.mesonFlags or [ ]) ++ [ (lib.mesonEnable "libsystemd" false) ];
    }
  );
  locales = pkgs.glibcLocales.override { allLocales = false; };
  recipe =
    variant: spatial:
    pkgs.dockerTools.streamLayeredImage {
      name = "postgres";
      tag = major + lib.optionalString spatial "-${variant}";
      contents = [
        pkgs.dockerTools.binSh
        pkgs.dockerTools.usrBinEnv
        pkgs.dockerTools.caCertificates
        (pkgs.dockerTools.fakeNss.override {
          extraPasswdLines = [ "postgres:x:999:999:PostgreSQL:/var/lib/postgresql:/bin/sh" ];
          extraGroupLines = [ "postgres:x:999:" ];
        })
      ];
      extraCommands = ''
        ln -s ${entrypoint} bin/docker-entrypoint.sh
        mkdir -p run/postgresql var/lib/postgresql tmp docker-entrypoint-initdb.d etc/pgbouncer
        ln -s /run var/run
        chmod 1777 tmp
      '';
      config = {
        Entrypoint = [ "docker-entrypoint.sh" ];
        Cmd = [ "postgres" ];
        StopSignal = "SIGINT";
        ExposedPorts."5432/tcp" = { };
        Env = [
          "PATH=${
            lib.makeBinPath [
              (server spatial)
              pgschema
              pgbouncer
              pgbackrest
              pkgs.bash
              pkgs.coreutils
              pkgs.findutils
              pkgs.gawk
              pkgs.getent
              pkgs.gosu
              pkgs.gzip
              pkgs.util-linuxMinimal
              pkgs.xz
              pkgs.zstd
            ]
          }:/usr/bin:/bin"
          "LANG=en_US.utf8"
          "PG_MAJOR=${major}"
          "PGDATA=/var/lib/postgresql/${major}/docker"
          "PG_VERSION=${postgresql.version}"
          "LOCALE_ARCHIVE=${locales}/lib/locale/locale-archive"
        ];
      };
    };
  image =
    variant: spatial:
    let
      inherit (recipe variant spatial) conf imageTag;
    in
    {
      name = "${variant}/${imageTag}";
      path =
        pkgs.runCommand "postgres-${imageTag}"
          {
            nativeBuildInputs = [
              pkgs.jq
              pkgs.pigz
              pkgs.regclient.regctl
            ];
            inherit conf;
          }
          ''
            set -o pipefail
            layout="ocidir://$out"
            blob() {
              regctl blob put "$layout" --format '{{json .}}' |
                jq -c --arg type "application/vnd.oci.image.$1" '{mediaType:$type, digest:.Digest, size:.Size}'
            }
            layer() {
              { tee >(sha256sum | cut -d' ' -f1 >>diffs); wait "$!"; } |
                pigz -n -1 | blob layer.v1.tar+gzip >>layers
            }
            jq -c '.store_layers[]' "$conf" | while read -r paths; do
              jq -r '.[]' <<<"$paths" |
                tar --sort=name --numeric-owner --owner=0 --group=0 --mtime="@$SOURCE_DATE_EPOCH" --hard-dereference -cf - -T - | layer
            done
            layer <"$(jq -r .customisation_layer "$conf")/layer.tar"
            jq --rawfile diffs diffs '
              {created,architecture,os,config,rootfs:{type:"layers",diff_ids:($diffs | split("\n") | map(select(length>0) | "sha256:" + .))}}
            ' "$conf" | blob config.v1+json >config
            jq -ns --slurpfile config config --slurpfile layers layers '
              {schemaVersion:2, mediaType:"application/vnd.oci.image.manifest.v1+json", config:$config[0], layers:$layers}
            ' | regctl manifest put "$layout:${imageTag}" --content-type application/vnd.oci.image.manifest.v1+json
          '';
    };
in
{
  postgres-images = pkgs.linkFarm "postgres-images" (
    lib.mapAttrsToList image {
      standard = false;
      spatial = true;
    }
  );
}
