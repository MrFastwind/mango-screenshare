{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.mango-screenshare;
in
{
  options.services.mango-screenshare = {
    enable = lib.mkEnableOption "the Mango ScreenCast portal";

    withPicker = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Build the default package with the GTK display and window picker.";
    };

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./package.nix { inherit (cfg) withPicker; };
      defaultText = lib.literalExpression "pkgs.callPackage ./package.nix { inherit (cfg) withPicker; }";
      description = "The mango-screenshare package to use.";
    };
  };

  config = lib.mkIf cfg.enable {
    xdg.portal = {
      enable = true;
      extraPortals = [ cfg.package ];
      config.mango."org.freedesktop.impl.portal.ScreenCast" = "mango";
    };
  };
}
