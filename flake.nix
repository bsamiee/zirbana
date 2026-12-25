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
          config,
          lib,
          pkgs,
          ...
        }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
          sdk = {
            node = { };
            dotnet = { };
            packages = [ pkgs.jq ];
          };
          rust.targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
        in
        {
          packages = lib.optionalAttrs isLinux (import ./images/postgres/image.nix { inherit lib pkgs; });

          # --- [ENVIRONMENTS]

          devEnvs = {
            pack = sdk // {
              packages = sdk.packages ++ [ pkgs.unzip ];
            };
            publish = sdk // {
              node.packageManager = null;
              packages = sdk.packages ++ [ pkgs.local.uv ];
            };
            engine = {
              python.sync = false;
              rust = rust // {
                components = [ "rust-src" ];
              };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.jactionlint
            ];
            regctl.packages = [ pkgs.regclient.regctl ];
            default = sdk // {
              inherit rust;
              python = { };
              packages = sdk.packages ++ [
                pkgs.local.cargo-nextest
                pkgs.local.ruff
                pkgs.jujutsu
                pkgs.local.ty
                pkgs.shellcheck
              ]
              ++ lib.optionals isLinux [
                pkgs.gitMinimal
                pkgs.local.docker
              ];
              variables = {
                DOPPLER_CONFIG = "dev";
                DOPPLER_PROJECT = "zirbana";
                PYTHONPATH = "$PRJ_ROOT/sdks/python/zirbana/python";
                RUST_BACKTRACE = "1";
                RUST_LIB_BACKTRACE = "0";
                UV_NO_INSTALL_WORKSPACE = "1";
              };
              links = {
                ".cache/editor-tools" = "${config.devShells.default.editorTools}";
                ".cache/lint" = "${inputs.platform.lib.mkLintHome pkgs}/.config";
              };
            };
          };

          # --- [SANDBOX]

          devSandbox = {
            drivers = isLinux;
            programs = [
              "oxlint"
              "pytest"
              "tsc"
              pkgs.local.docker-client
              pkgs.local.ruff
              pkgs.local.ty
            ];
            definition = {
              project.name = "zirbana";
              sandbox = {
                machine = "large";
                environment = "rasm";
              };
              build.output_dirs = [
                ".cache/.build"
                "target"
              ];
              run = {
                script = "flakenv exec --";
                github_token = true;
                env = {
                  IMAGE_ROOTS = "$HOME/.local/share/pnpm /usr/local/cargo $PWD/.venv $PWD/.cache/.build/cargo";
                  OTEL_EXPORTER_OTLP_TIMEOUT = "2000";
                  OTEL_RESOURCE_ATTRIBUTES = "host.name=boat,boat.sandbox.name=$BOATPARTY_MEMBER";
                  UV_LINK_MODE = "copy";
                  UV_NO_CACHE = "1";
                  pnpm_config_store_dir = "$HOME/.local/share/pnpm/store";
                };
              };
              setup = [
                {
                  name = "images";
                  check = ''find "$HOME/.local/images" -name '*.sqsh' 2>/dev/null | xargs -r -d '\n' -n1 basename -s .sqsh | xargs -r -d '\n' -n1 systemd-escape -u -p | xargs -r -d '\n' -n1 mountpoint -q'';
                  run = ''
                    set -eu
                    attach() {
                        target="$(systemd-escape -u -p "$(basename -s .sqsh "$1")")"
                        lower="/run/images$target"
                        upper="/var/tmp/images$target"
                        sudo mkdir -p "$lower" "$upper/upper" "$upper/work"
                        mkdir -p "$target" 2>/dev/null || sudo mkdir -p "$target"
                        mountpoint -q "$lower" || sudo mount -t squashfs -o loop,ro,threads=multi "$1" "$lower"
                        sudo chown --reference="$lower" "$upper/upper"
                        sudo chmod --reference="$lower" "$upper/upper"
                        mountpoint -q "$target" || sudo mount -t overlay overlay -o "lowerdir=$lower,upperdir=$upper/upper,workdir=$upper/work" "$target"
                    }
                    find "$HOME/.local/images" -name '*.sqsh' | while read -r image; do attach "$image"; done
                  '';
                }
                {
                  name = "sysctl";
                  run = "sudo sysctl -qw fs.inotify.max_user_instances=524288 fs.inotify.max_user_watches=524288";
                }
              ];
              ensure = [
                {
                  name = "snapshot-scope";
                  check = ''test -f "$HOME/.boatignore" && printf "%s\n" $IMAGE_ROOTS | grep -v "^$HOME/" | xargs -r -I{} test -f {}/.boatignore'';
                  run = ''
                    set -eu
                    {
                        printf '%s\n' $IMAGE_ROOTS | grep "^$HOME/" | sed "s|^$HOME||; s|\$|/|"
                        printf '/%s/.cache/.build/**/incremental/\n' "''${PWD#"$HOME"/}"
                    } > "$HOME/.boatignore"
                    printf '%s\n' $IMAGE_ROOTS | grep -v "^$HOME/" | while read -r root; do
                        sudo install -d -o "$(id -u)" -g "$(id -g)" "$root"
                        printf '%s\n' '*' '!.boatignore' > "$root/.boatignore"
                    done
                  '';
                }
                {
                  name = "workspace";
                  key_files = [
                    "flake.lock"
                    "pnpm-lock.yaml"
                    "uv.lock"
                  ];
                  timeout_seconds = 3600;
                  check = "test -x .venv/bin/python && test -e node_modules/zirbana/package.json && test -e node_modules/typescript/package.json";
                  run = "flakenv exec -- dev-setup";
                }
                {
                  name = "docker";
                  check = ''test "$(docker version --format '{{.Server.Version}}' 2>/dev/null)" = ${pkgs.local.docker.version}'';
                  run = ''
                    set -eu
                    engine="$(flakenv exec -- sh -c 'readlink -f "$(command -v dockerd)"')"
                    printf '%s\n' '${
                      builtins.toJSON {
                        default-address-pools = [
                          {
                            base = "172.16.0.0/12";
                            size = 24;
                          }
                        ];
                        log-driver = "local";
                        userland-proxy = false;
                      }
                    }' | sudo install -D -m 644 /dev/stdin /etc/docker/daemon.json
                    printf '[Service]\nExecStart=\nExecStart=%s -H fd:// --containerd=/run/containerd/containerd.sock\n' "$engine" |
                        sudo install -D -m 644 /dev/stdin /etc/systemd/system/docker.service.d/engine.conf
                    sudo systemctl daemon-reload
                    sudo systemctl reset-failed docker.service docker.socket
                    sudo systemctl restart docker.socket docker.service
                  '';
                }
              ];
              base = {
                max_age_hours = 24;
                warm = ''
                  set -eu
                  flakenv exec -- cargo fetch --locked
                  flakenv exec -- cargo test --workspace --no-run
                  flakenv exec -- cargo test -p zirbana-cli --test host --no-run
                  flakenv exec -- cargo clippy --workspace --all-targets --all-features
                  rm -rf .cache/.build/cargo/debug/incremental
                  mkdir -p "$HOME/.local/images"
                  pack() {
                      image="$HOME/.local/images/$(systemd-escape -p "$1")"
                      sudo mksquashfs "$1" "$image.new" -comp zstd -Xcompression-level 3 -b 1M -noappend -no-progress -quiet
                      sudo chown "$(id -u):$(id -g)" "$image.new"
                      mv "$image.new" "$image.sqsh"
                      mountpoint -q "$1" || sudo find "$1" -mindepth 1 ! -name .boatignore -delete
                  }
                  for root in $IMAGE_ROOTS; do pack "$root"; done
                '';
              };
            };
          };
        };
    };
}
