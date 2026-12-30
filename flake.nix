{
  description = "Mycelium Runtime 0.4.0, and a chat window that uses it";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.nixpkgs-stable.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    { nixpkgs, nixpkgs-stable, ... }:
    let
      version = "0.4.0";
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "claude-code";
      };
    in
    {
      packages.x86_64-linux.default = pkgs.callPackage ./package.nix {
        inherit version;
        built = "1798634360";
        programs = pkgs.fetchurl {
          url = "https://github.com/mycelium-app/mycelium-next/releases/download/v${version}/mycelium-runtime-0.4.0-x86_64-linux.tar.xz";
          sha256 = "4e8ff9ca17c0d166412cfc75a80ba0b4875fefea09e13cc15b13cf98a8556f94";
        };
        manifests = pkgs.lib.filesystem.listFilesRecursive ./apps;
        inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
      };
    };
}
