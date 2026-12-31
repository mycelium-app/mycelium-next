{
  lib,
  aws-lc,
  callPackage,
  craneLib,
  pkg-config,
  fontconfig,
  freetype,
  libxkbcommon,
  sqlite,
}:

let
  buildInputs = [
    aws-lc
    fontconfig
    freetype
    libxkbcommon
    sqlite
  ];
  manifests = lib.filter builtins.pathExists (
    map (crate: ../crates + "/${crate}/app.json") (lib.attrNames (builtins.readDir ../crates))
  );
  programs = [
    "chats_app"
    "runtime_app"
    "runtime_arbiter"
    "runtime_connect"
    "runtime_keeper"
    "runtime_mcp"
    "runtime_proxy"
    "runtime_sandbox"
    "runtime_server"
  ]
  ++ lib.concatMap (
    manifest:
    let
      inherit (lib.importJSON manifest) server;
    in
    [
      server
      "${lib.removeSuffix "_server" server}_app"
    ]
  ) manifests;
  cargoExtraArgsFor =
    programs:
    lib.concatStringsSep " " ([ "--locked" ] ++ map (program: "--package=${program}") programs);
  # Cargo compiles a library again if its folder has another path.
  librariesOf = root: {
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = root + "/Cargo.lock"; };
    postConfigure = ''
      if [ "$NIX_BUILD_TOP" = /build ]; then
        ln -s "$cargoVendorDir" "$NIX_BUILD_TOP/libraries"
        substituteInPlace "$CARGO_HOME/config.toml" \
          --replace-fail "$cargoVendorDir" "$NIX_BUILD_TOP/libraries"
      fi
    '';
  };
  dependencies = callPackage ./dependencies.nix { inherit craneLib; };
  dependenciesOf =
    root: programs: cargoArtifacts:
    dependencies (
      librariesOf root
      // {
        inherit root buildInputs cargoArtifacts;
        cargoExtraArgs = cargoExtraArgsFor programs;
        nativeBuildInputs = [ pkg-config ];
      }
    );
  isInBase = program: builtins.pathExists (./base/crates + "/${program}");
  baseDependencies = dependenciesOf ./base (lib.filter isInBase programs) null;
in
craneLib.buildPackage (
  librariesOf ../.
  // {
    pname = "mycelium-runtime-programs";
    version = (lib.importTOML ../Cargo.toml).workspace.package.version;
    inherit buildInputs;
    cargoExtraArgs = cargoExtraArgsFor programs;
    cargoArtifacts = dependenciesOf ../. programs baseDependencies;

    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions [
        ../Cargo.toml
        ../Cargo.lock
        ../crates
      ];
    };
    doCheck = false;

    nativeBuildInputs = [ pkg-config ];

    passthru = { inherit manifests programs; };
  }
)
