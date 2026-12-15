# Unvalidated locally (Nix unavailable). The first nix build generates flake.lock.
{
  description = "JLD local JSON Lines search";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { nixpkgs, flake-utils, ... }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
      in {
        packages = rec {
          jld = pkgs.rustPlatform.buildRustPackage {
            pname = "jld";
            version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [ "-p" "jld-cli" ];
            # zstd-sys builds its bundled C sources.
            nativeBuildInputs = [ pkgs.stdenv.cc ];
            doCheck = false;
            meta = {
              mainProgram = "jld";
              license = pkgs.lib.licenses.mit;
            };
          };
          default = jld;
        };

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [
            rustup
            cargo-fuzz
            rust-analyzer
            clippy
            cargo-deny
          ];
        };
      });
}
