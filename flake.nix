{
  description = "jarul: a Wayland-native application launcher and overlay surface";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;

      runtimeLibs = pkgs: with pkgs; [
        libGL
        libxkbcommon
        wayland
        fontconfig
        freetype
      ];

      mkShell = pkgs: pkgs.mkShell {
        packages = with pkgs; [
          rustc
          cargo
          rustfmt
          clippy
          pkg-config
        ];
        buildInputs = runtimeLibs pkgs;
        shellHook = ''
          export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath (runtimeLibs pkgs)}:$LD_LIBRARY_PATH"
        '';
      };
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          jarul = import ./nix/package.nix {
            inherit pkgs;
            runtimeLibs = runtimeLibs pkgs;
          };
        in
        {
          inherit jarul;
          default = jarul;
          jarul-bin = import ./nix/binary.nix { inherit pkgs; };
        }
      );

      devShells = forAllSystems (system: {
        default = mkShell nixpkgs.legacyPackages.${system};
      });

      checks = forAllSystems (system: {
        jarul = self.packages.${system}.jarul;
      });

      apps = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          updateRelease = pkgs.writeShellApplication {
            name = "update-release";
            runtimeInputs = with pkgs; [
              curl
              nix
              coreutils
              gnused
              git
            ];
            text = builtins.readFile ./nix/update-release.sh;
          };
        in
        {
          update-release = {
            type = "app";
            program = "${updateRelease}/bin/update-release";
          };
        }
      );

      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt-rfc-style);
    };
}
