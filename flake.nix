{
  description = "Mycelium Runtime 0.7.0, and a chat window that uses it";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.nixpkgs-stable.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-stable,
    }:
    let
      version = "0.7.0";
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "claude-code";
      };
    in
    import ./service.nix { package = self.packages.x86_64-linux.default; }
    // {
      packages.x86_64-linux.default = pkgs.callPackage ./package.nix {
        inherit version;
        built = "1798660582";
        programs = pkgs.fetchurl {
          url = "https://github.com/mycelium-app/mycelium-next/releases/download/v${version}/mycelium-runtime-0.7.0-x86_64-linux.tar.xz";
          sha256 = "6564cc3a03ea44c221a7c9c194db204903fd424f31861ce0aa189cb4ace4d783";
        };
        manifests = pkgs.lib.filesystem.listFilesRecursive ./apps;
        inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
      };
    };
}
