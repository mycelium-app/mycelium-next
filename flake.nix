{
  description = "Mycelium Runtime 0.8.0, and a chat window that uses it";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.nixpkgs-stable.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-stable,
    }:
    let
      version = "0.8.0";
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "claude-code";
      };
    in
    import ./service.nix { package = self.packages.x86_64-linux.default; }
    // {
      packages.x86_64-linux.default = pkgs.callPackage ./package.nix {
        inherit version;
        built = "1798667761";
        programs = pkgs.fetchurl {
          url = "https://github.com/mycelium-app/mycelium-next/releases/download/v${version}/mycelium-runtime-0.8.0-x86_64-linux.tar.xz";
          sha256 = "e2f2492a6ad7ba6a03ea34f89917694f40754e1947900a6a0996d94518f7f50c";
        };
        manifests = pkgs.lib.filesystem.listFilesRecursive ./apps;
        inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
      };
    };
}
