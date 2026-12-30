{ lib, pkgs }:
let
  postgresql = pkgs.postgresql_19;
  major = lib.versions.major postgresql.version;
  entrypoint = pkgs.fetchurl {
    url = "https://raw.githubusercontent.com/docker-library/postgres/5f4fd2610c1a678ef1bc7ec2962e39f32d895387/docker-entrypoint.sh";
    hash = "sha256-AeoDZS+hzeQp8ocOYnE9jzE3uwPzb/GyUi5QdL39OQU=";
    executable = true;
  };
  release =
    package: version: changes:
    if lib.versionOlder package.version version then
      package.overrideAttrs (final: previous: { inherit version; } // changes final previous)
    else
      package;
  server =
    spatial:
    postgresql.withPackages (
      extensions:
      lib.attrValues {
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
          pg_roaringbitmap
          pg_safeupdate
          pg_tle
          pg_topn
          pgactive
          pgddl
          pgmq
          pgsodium
          pgsql-http
          pgtap
          pgvector
          plperl
          plpgsql_check
          rum
          system_stats
          tds_fdw
          vectorchord
          wal2json
          ;
      }
      ++ [
        (release extensions.pg_textsearch "1.7.0" (
          _: previous: {
            src = previous.src.override { hash = "sha256-cKdfNePSS1MntabOItsCLARoa7efGBayMb7PyNXE84M="; };
          }
        ))
        (release extensions.pgaudit "19.0" (
          final: previous: {
            src = previous.src.override {
              tag = final.version;
              hash = "sha256-uSk1tZzj371WAKecWDc/CQVyN2e4TcY3grK+tyhDpZ4=";
            };
          }
        ))
        (pkgs.runCommand "pg_jsonschema-runtime" { nativeBuildInputs = [ pkgs.removeReferencesTo ]; } ''
          cp -r --no-preserve=mode ${extensions.pg_jsonschema} "$out"
          remove-references-to -t ${postgresql.dev} "$out/lib/pg_jsonschema.so"
        '')
      ]
      ++ lib.optionals spatial [
        extensions.pointcloud
        (release extensions.pgrouting "4.1.0" (
          _: previous: {
            src = previous.src.override { hash = "sha256-5y/TzTaJKQm8uhsUh1iRRhi8/iDQRr+Rr8cc2mQPVjw="; };
          }
        ))
        (release extensions.h3-pg "4.5.0" (
          _: previous: {
            src = previous.src.override {
              owner = "postgis";
              hash = "sha256-ixOPiRhHSG7Rc7LP9GfLM300IiokHF+tABR/iuKu77U=";
            };
            postPatch = "";
            buildInputs = [ ];
            cmakeFlags = [
              (lib.cmakeFeature "FETCHCONTENT_SOURCE_DIR_H3" "${pkgs.h3_4.src.override {
                tag = "v4.5.0";
                hash = "sha256-P03A3xuGqc58Al1hD2qrOCKyKEqD/HbrY4RhFQZGs84=";
              }}")
            ];
          }
        ))
        (
          (release (extensions.postgis.override { withSfcgal = true; }) "3.7.1" (
            _: previous: {
              src = previous.src.override { hash = "sha256-+Uc+K2u2IJ/pKS3G4ldcL6xLtFAyWa5hBmn/b1TLTYw="; };
            }
          )).overrideAttrs
            (previous: {
              buildInputs = previous.buildInputs ++ [ pkgs.gmp ];
              doCheck = false;
            })
        )
      ]
    );
  pgbouncer = release (pkgs.pgbouncer.override { systemdSupport = false; }) "1.26.2" (
    _: previous: {
      src = previous.src.overrideAttrs {
        outputHash = "sha256-vDxyQRYM2hZI00qJvqMXsqC+XbCidrQjK0qIDWA5Vtc=";
      };
    }
  );
  pgbackrest = release pkgs.pgbackrest "2.60.2" (
    final: _: {
      src = pkgs.fetchurl {
        url = "https://github.com/pgbackrest/pgbackrest/releases/download/release/${final.version}/pgbackrest-${final.version}.tar.gz";
        hash = "sha256-7vQef9r7kln8vF/+c1OTOyX7+N3K//WtatjV0SgbOFc=";
      };
      mesonFlags = [ (lib.mesonEnable "libsystemd" false) ];
    }
  );
  image =
    variant: spatial:
    let
      inherit
        (pkgs.dockerTools.streamLayeredImage {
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
                  pgbouncer
                  pgbackrest
                  pkgs.bash
                  pkgs.coreutils
                  pkgs.findutils
                  pkgs.gawk
                  pkgs.getent
                  pkgs.gosu
                  pkgs.gzip
                  pkgs.less
                  pkgs.util-linuxMinimal
                  pkgs.xz
                  pkgs.zstd
                ]
              }:/usr/bin:/bin"
              "LANG=en_US.utf8"
              "LOCALE_ARCHIVE=${pkgs.glibcLocalesUtf8}/lib/locale/locale-archive"
              "PG_MAJOR=${major}"
              "PGDATA=/var/lib/postgresql/${major}/docker"
            ];
          };
        })
        conf
        imageTag
        ;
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
          }
          ''
            layout="ocidir://$out"
            blob() {
              regctl blob put "$layout" --format '{{json .}}' |
                jq --arg type "application/vnd.oci.image.$1" '{mediaType:$type, digest:.Digest, size:.Size}'
            }
            layer() {
              { tee >(sha256sum | jq -R '"sha256:" + .[:64]' >>diffs); wait "$!"; } |
                pigz -n -1 | blob layer.v1.tar+gzip >>layers
            }
            jq -r '.store_layers[] | join(" ")' ${conf} | while read -ra paths; do
              tar --sort=name --numeric-owner --owner=0 --group=0 --mtime="@$SOURCE_DATE_EPOCH" --hard-dereference -c "''${paths[@]}" | layer
            done
            layer <"$(jq -r .customisation_layer ${conf})/layer.tar"
            jq --slurpfile diffs diffs '{created, architecture, os, config, rootfs:{type:"layers", diff_ids:$diffs}}' ${conf} |
              blob config.v1+json >config
            jq -n '{schemaVersion:2, mediaType:"application/vnd.oci.image.manifest.v1+json", config:input, layers:[inputs]}' config layers |
              blob manifest.v1+json |
              jq '{schemaVersion:2, manifests:[. + {annotations:{"org.opencontainers.image.ref.name":"${imageTag}"}}]}' >"$out/index.json"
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
