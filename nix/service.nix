{ package }:

let
  options = lib: {
    services.mycelium-runtime = {
      enable = lib.mkEnableOption "Mycelium Runtime from login on, as a systemd user service";
      package = lib.mkOption {
        type = lib.types.package;
        default = package;
        defaultText = lib.literalMD "the package of this flake";
        description = "The Mycelium Runtime to start.";
      };
    };
  };
  description = "Mycelium Runtime";
  limits = {
    StartLimitIntervalSec = 60;
    StartLimitBurst = 5;
  };
  serviceFor = lib: config: {
    ExecStart = lib.getExe' config.services.mycelium-runtime.package "runtime_server";
    Restart = "on-failure";
    RestartSec = 3;
    KillMode = "process";
  };
  path = "/run/wrappers/bin:%h/.nix-profile/bin:%h/.local/state/nix/profile/bin:/etc/profiles/per-user/%u/bin:/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:/usr/local/bin:/usr/bin:/bin";
in
{
  homeManagerModules.default =
    { config, lib, ... }:
    {
      options = options lib;
      config = lib.mkIf config.services.mycelium-runtime.enable {
        systemd.user.services.mycelium-runtime = {
          Unit = limits // {
            Description = description;
          };
          Service = serviceFor lib config // {
            Environment = [ "PATH=${path}" ];
          };
          Install.WantedBy = [ "default.target" ];
        };
      };
    };

  nixosModules.default =
    { config, lib, ... }:
    {
      options = options lib;
      config = lib.mkIf config.services.mycelium-runtime.enable {
        systemd.user.services.mycelium-runtime = {
          inherit description;
          unitConfig = limits // {
            ConditionUser = "!@system";
          };
          serviceConfig = serviceFor lib config;
          environment.PATH = lib.mkForce path;
          wantedBy = [ "default.target" ];
        };
      };
    };
}
