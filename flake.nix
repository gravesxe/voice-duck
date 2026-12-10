{
  description = "Duck every other app's audio while someone speaks in a voice app (PipeWire)";

  inputs = {
    nixpkgs = {
      url = "github:nixos/nixpkgs/nixos-unstable";
    };
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: {
        voice-duck = pkgs.callPackage ./nix/package.nix { };
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.voice-duck;
      });

      overlays = {
        default = final: _prev: {
          voice-duck = final.callPackage ./nix/package.nix { };
        };
      };

      homeManagerModules = {
        default = self.homeManagerModules.voice-duck;
        voice-duck =
          { pkgs, lib, ... }:
          {
            imports = [ ./nix/hm-module.nix ];
            services = {
              voice-duck = {
                package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
              };
            };
          };
      };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = [
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
          ];
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
