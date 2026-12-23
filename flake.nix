{
  description = "Portal backend for Mango implementing ScreenCast";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    {
      self,
      nixpkgs,
      ...
    }:
    let
      eachSystem = nixpkgs.lib.genAttrs nixpkgs.lib.platforms.linux;
      pkgsFor = eachSystem (
        system:
        nixpkgs.legacyPackages.${system}.appendOverlays [
          self.overlays.default
        ]
      );
    in
    {
      formatter = eachSystem (system: pkgsFor.${system}.nixfmt);

      nixosModules.default = import ./nix/nixos.nix;

      overlays.default = final: _prev: {
        mango-screenshare = final.callPackage ./nix/package.nix { };
      };

      packages = eachSystem (system: {
        default = pkgsFor.${system}.mango-screenshare;
        mango-screenshare = pkgsFor.${system}.mango-screenshare;
      });

      devShells = eachSystem (system: {
        default = pkgsFor.${system}.callPackage ./nix/shell.nix { };
      });
    };
}
