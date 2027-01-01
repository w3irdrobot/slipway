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
  mainProgram = cfg.package.meta.mainProgram or "slipway";
  # Manual launches after quitting the service need the same login policy.
  package =
    if cfg.autostart.enable then
      pkgs.symlinkJoin {
        name = "slipway-managed";
        paths = [ cfg.package ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        postBuild = ''
          wrapProgram "$out/bin/${mainProgram}" --add-flags --autostart-managed
        '';
        meta = { inherit mainProgram; };
      }
    else
      cfg.package;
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
        systemd user service and disabling the in-app login switch
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ package ];

    systemd.user.services.slipway = lib.mkIf cfg.autostart.enable {
      Unit = {
        Description = "Slipway Tailscale tray and desktop app";
        PartOf = [ "graphical-session.target" ];
        After = [ "graphical-session.target" ];
      };

      Service = {
        ExecStart = "${lib.getExe package} --minimized";
        Restart = "on-failure";
        RestartSec = 3;
      };

      Install = {
        WantedBy = [ "graphical-session.target" ];
      };
    };
  };
}
