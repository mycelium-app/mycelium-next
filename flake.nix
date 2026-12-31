{
  description = "Mycelium Runtime 0.12.3, and a chat window that uses it";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.nixpkgs-stable.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-stable,
    }:
    let
      version = "0.12.3";
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "claude-code";
      };
    in
    import ./service.nix { package = self.packages.x86_64-linux.default; }
    // {
      packages.x86_64-linux.default = pkgs.callPackage ./package.nix {
        inherit version;
        built = "1798731277";
        programs = pkgs.fetchurl {
          url = "https://github.com/mycelium-app/mycelium-next/releases/download/v${version}/mycelium-runtime-0.12.3-x86_64-linux.tar.xz";
          sha256 = "235dfac0268bfa8266a658c187bd5b77fbee2efed956d6f3914ab725ba0addf6";
        };
        manifests = pkgs.lib.filesystem.listFilesRecursive ./apps;
        inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
      };
    };
}
