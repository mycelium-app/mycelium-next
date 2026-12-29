{
  lib,
  craneLib,
  runCommand,
}:

{ root, cargoExtraArgs, ... }@args:
let
  version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;
  unversioned =
    text: lib.replaceStrings [ ''version = "${version}"'' ] [ ''version = "0.0.0"'' ] text;

  manifest = builtins.toFile "Cargo.toml" (unversioned (builtins.readFile (root + "/Cargo.toml")));
  lock = builtins.toFile "Cargo.lock" (
    lib.concatMapStringsSep "[[package]]" (
      package: if lib.hasInfix "\nsource = " package then package else unversioned package
    ) (lib.splitString "[[package]]" (builtins.readFile (root + "/Cargo.lock")))
  );
  manifests = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.fileFilter (file: file.name == "Cargo.toml") (root + "/crates");
  };
  crates = lib.attrNames (builtins.readDir (root + "/crates"));
  programs = lib.filter (crate: builtins.pathExists (../crates + "/${crate}/src/main.rs")) crates;
  namedTests = lib.concatMap (
    crate:
    map (test: "${crate}/tests/${test.name}.rs") (
      (lib.importTOML (root + "/crates/${crate}/Cargo.toml")).test or [ ]
    )
  ) crates;
in
craneLib.mkCargoDerivation (
  removeAttrs args [
    "root"
    "cargoExtraArgs"
  ]
  // {
    pname = "mycelium-runtime-deps";
    version = "0.0.0";
    doCheck = false;
    src = runCommand "mycelium-runtime-manifests" { } ''
      cp -r --no-preserve=mode ${manifests} $out
      cp ${manifest} $out/Cargo.toml
      cp ${lock} $out/Cargo.lock
      for crate in $out/crates/*; do
        mkdir $crate/src
        touch $crate/src/lib.rs
      done
      for program in ${toString programs}; do
        echo 'fn main() {}' > $out/crates/$program/src/main.rs
      done
      for test in ${toString namedTests}; do
        install -D /dev/null $out/crates/$test
      done
    '';
    buildPhaseCargoCommand = "cargoWithProfile build ${cargoExtraArgs}";
  }
)
