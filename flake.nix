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
        }
        // nixpkgs.lib.optionalAttrs (system == "x86_64-linux") {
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
          runtimeInputs = with pkgs; [
            curl
            nix
            coreutils
            gnused
            gawk
            gnugrep
            git
          ];
          helpText = pkgs.writeText "jarul-help.txt" (builtins.readFile ./nix/help.txt);
          update = pkgs.writeShellApplication {
            name = "update";
            inherit runtimeInputs;
            text = ''
              export UPDATE_TAG_SCRIPT=${./nix/update-tag.sh}
              export UPDATE_HASH_SCRIPT=${./nix/update-hash.sh}
              export HELP_TEXT=${helpText}
              ${builtins.readFile ./nix/update.sh}
            '';
          };
          help = pkgs.writeShellApplication {
            name = "help";
            text = "cat ${helpText}";
          };
        in
        {
          # `nix run .#update -- tag patch` / `-- hash` / `-- help`
          update = {
            type = "app";
            program = "${update}/bin/update";
          };
          # `nix run .#help`
          help = {
            type = "app";
            program = "${help}/bin/help";
          };
        }
      );

      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt-rfc-style);
    };
}
