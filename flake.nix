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
      fromSource = pkgs.callPackage ./nix/programs.nix { craneLib = crane.mkLib pkgs; };
      packageOf =
        version: programs:
        pkgs.callPackage ./nix/package.nix {
          inherit programs version;
          inherit (fromSource) manifests;
          built = self.lastModified;
          inherit (nixpkgs-stable.legacyPackages.x86_64-linux) opencode;
        };
    in
    import ./nix/service.nix { package = self.packages.x86_64-linux.default; }
    // {
      packages.x86_64-linux = {
        default = packageOf fromSource.version fromSource;
        aws-lc-for-older-glibc = pkgs.callPackage ./nix/portable/aws-lc.nix { };
      };
      devShells.x86_64-linux.release = pkgs.mkShell {
        packages = [
          pkgs.cargo
          pkgs.rustc
          pkgs.pkg-config
        ];
        inherit (fromSource) buildInputs;
        RELEASE_PROGRAMS = toString fromSource.programs;
      };
      lib.packageOf = packageOf;
    };
}
