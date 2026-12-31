{
  description = "Declare whole backends: machines, networks, databases, apps, daemons and background work";

  # --- [INPUTS] -------------------------------------------------------------------------

  inputs = {
    platform.url = "github:bsamiee/Parametric_Forge";
    flake-parts.follows = "platform/flake-parts";
    nixpkgs.follows = "platform/nixpkgs";
  };

  # --- [OUTPUTS] ------------------------------------------------------------------------

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.platform.flakeModules.default ];

      perSystem =
        {
          lib,
          pkgs,
          ...
        }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
          sdk = {
            node = { };
            dotnet = { };
          };
          stub =
            library:
            pkgs.writeText "${baseNameOf library}.tbd" ''
              --- !tapi-tbd
              tbd-version: 4
              targets: [ arm64-macos ]
              install-name: /${library}
              ...
            '';
          macosSdk = pkgs.linkFarm "macos-sdk" (
            {
              "usr/lib/libSystem.tbd" = "${pkgs.zig}/lib/zig/libc/darwin/libSystem.tbd";
              "usr/lib/libobjc.tbd" = stub "usr/lib/libobjc.A.dylib";
            }
            //
              lib.genAttrs'
                [
                  "CoreFoundation"
                  "CoreServices"
                  "Foundation"
                  "IOKit"
                  "OpenDirectory"
                  "Security"
                  "SystemConfiguration"
                ]
                (
                  framework:
                  let
                    library = "System/Library/Frameworks/${framework}.framework/${framework}";
                  in
                  lib.nameValuePair "${library}.tbd" (stub library)
                )
          );
        in
        {
          packages = lib.optionalAttrs isLinux (import ./images/postgres/image.nix { inherit lib pkgs; });

          # --- [ENVIRONMENTS]

          devEnvs = {
            release = sdk // {
              rust = {
                components = [ ];
                targets = [ ];
              };
              packages = [
                pkgs.local.uv
                pkgs.unzip
                pkgs.gnutar
                pkgs.gzip
              ];
            };
            engine = {
              python.sync = false;
              rust = {
                components = [ ];
                inherit ((lib.importTOML ./rust-toolchain.toml).toolchain) targets;
              };
              packages = [ pkgs.zig ];
              variables = {
                CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS = "-Clink-arg=-Wl,-undefined,dynamic_lookup";
                SDKROOT = "${macosSdk}";
              };
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.local.arbitre
              pkgs.renovate
            ];
            default = sdk // {
              rust.targets = [ ];
              python = { };
              packages = [
                pkgs.cargo-edit
                pkgs.jujutsu
                pkgs.local.cargo-nextest
                pkgs.local.ruff
                pkgs.local.ty
              ]
              ++ lib.optional isLinux pkgs.gitMinimal;
              variables = {
                DOPPLER_CONFIG = "dev";
                DOPPLER_PROJECT = "zirbana";
                PYTHONPATH = "$PRJ_ROOT/sdks/python/zirbana/python";
                UV_NO_INSTALL_WORKSPACE = "1";
              };
              links.".cache/lint" = "${inputs.platform.lib.mkLintHome pkgs}/.config";
            };
          };

          # --- [SANDBOX]

          devSandbox = {
            docker = true;
            warm = [
              "cargo test --workspace --all-features --no-run"
              "cargo clippy --workspace --all-targets --all-features"
            ];
            definition = rec {
              project.name = "zirbana";
              sandbox = {
                environment = project.name;
                machine = "xlarge";
              };
              base.environment = "bp-builder";
              run = {
                env.CARGO_INCREMENTAL = "0";
                github_token = true;
                shards."cargo nextest run" = [ ];
              };
            };
          };
        };
    };
}
