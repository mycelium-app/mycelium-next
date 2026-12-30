{
  description = "Mycelium Runtime, and a chat window that uses it";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.nixpkgs-stable.url = "github:NixOS/nixpkgs/nixos-26.11";
  inputs.crane.url = "github:ipetkov/crane/v0.24.0";

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-stable,
      crane,
    }:
    let
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "claude-code";
      };
    in
    {
      packages.x86_64-linux = {
        default = pkgs.callPackage ./nix/package.nix {
          craneLib = crane.mkLib pkgs;
          built = self.lastModified;
          inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
        };
      };
    };
}
