{
  description = "Mycelium Runtime 0.13.0, and a chat window that uses it";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.nixpkgs-stable.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-stable,
    }:
    let
      version = "0.13.0";
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "claude-code";
      };
    in
    import ./service.nix { package = self.packages.x86_64-linux.default; }
    // {
      packages.x86_64-linux.default = pkgs.callPackage ./package.nix {
        inherit version;
        built = "1798747936";
        programs = pkgs.fetchurl {
          url = "https://github.com/mycelium-app/mycelium-next/releases/download/v${version}/mycelium-runtime-0.13.0-x86_64-linux.tar.xz";
          sha256 = "9ed233e631452288f95f0fe162106d00f16d2eb32e41bc423bd2f5bd84e537e2";
        };
        manifests = pkgs.lib.filesystem.listFilesRecursive ./apps;
        inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
      };
    };
}
