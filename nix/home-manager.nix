self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.slipway;
  defaultPackage = self.packages.${pkgs.stdenv.hostPlatform.system}.slipway;
in
{
  options.programs.slipway = {
    enable = lib.mkEnableOption "Slipway, a Linux tray and desktop app for a Tailscale tailnet";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      defaultText = lib.literalExpression "inputs.slipway.packages.\${pkgs.stdenv.hostPlatform.system}.slipway";
      description = "The Slipway package to install.";
    };

    autostart = {
      enable = lib.mkEnableOption ''
        starting Slipway minimized to the tray at graphical login via a
        systemd user service. Leave the in-app "Start Slipway at login"
        toggle off when using this option
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    systemd.user.services.slipway = lib.mkIf cfg.autostart.enable {
      Unit = {
        Description = "Slipway Tailscale tray and desktop app";
        PartOf = [ "graphical-session.target" ];
        After = [ "graphical-session.target" ];
      };

      Service = {
        ExecStart = "${lib.getExe cfg.package} --minimized";
        Restart = "on-failure";
        RestartSec = 3;
      };

      Install = {
        WantedBy = [ "graphical-session.target" ];
      };
    };
  };
}
