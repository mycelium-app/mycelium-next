{
  lib,
  aws-lc,
  bubblewrap,
  callPackage,
  craneLib,
  makeWrapper,
  makeDesktopItem,
  copyDesktopItems,
  pkg-config,
  fontconfig,
  freetype,
  git,
  claude-agent-acp,
  codex-acp,
  mistral-vibe,
  nono,
  opencode,
  openssh,
  restic,
  libxkbcommon,
  sqlite,
  sway,
  vulkan-loader,
  wayland,
  wayvnc,
  built,
}:

let
  agents = [
    claude-agent-acp
    codex-acp
    mistral-vibe
    opencode
  ];
  buildInputs = [
    aws-lc
    fontconfig
    freetype
    libxkbcommon
    sqlite
  ];
  manifestOf = crate: ../crates + "/${crate}/app.json";
  isServerOfApp = crate: builtins.pathExists (manifestOf crate);
  apps = map (
    crate:
    lib.importJSON (manifestOf crate)
    // {
      manifest = manifestOf crate;
      window = "${lib.removeSuffix "_server" crate}_app";
    }
  ) (lib.filter isServerOfApp (lib.attrNames (builtins.readDir ../crates)));
  windows = [
    "chats_app"
    "runtime_app"
  ]
  ++ map (app: app.window) apps;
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
  ++ lib.concatMap (app: [
    app.server
    app.window
  ]) apps;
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
    pname = "mycelium-runtime";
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

    nativeBuildInputs = [
      copyDesktopItems
      makeWrapper
      pkg-config
    ];

    desktopItems = [
      (makeDesktopItem {
        name = "mycelium-chats";
        desktopName = "Mycelium Chats";
        exec = "chats_app";
        categories = [ "Development" ];
      })
      (makeDesktopItem {
        name = "mycelium-runtime";
        desktopName = "Mycelium Runtime";
        exec = "runtime_app";
        categories = [ "Development" ];
      })
    ]
    ++ map (
      app:
      makeDesktopItem {
        name = "mycelium-${app.app}";
        desktopName = "Mycelium ${app.name}";
        exec = app.window;
        categories = [ "Development" ];
      }
    ) apps;

    postInstall = ''
      ${lib.concatMapStrings (app: ''
        install -D -m 444 ${app.manifest} $out/share/mycelium-runtime/apps/${app.app}.json
      '') apps}
      echo ${toString built} > $out/share/mycelium-runtime/built
      for app in ${toString windows}; do
        wrapProgram $out/bin/$app \
          --prefix PATH : $out/bin:${lib.makeBinPath [ git ]} \
          --prefix LD_LIBRARY_PATH : ${
            lib.makeLibraryPath [
              vulkan-loader
              wayland
            ]
          }
      done
      wrapProgram $out/bin/runtime_server \
        --prefix PATH : $out/bin:${
          lib.makeBinPath [
            bubblewrap
            git
            nono
            restic
          ]
        } \
        --suffix PATH : ${lib.makeBinPath (agents ++ [ openssh ])} \
        --set MYCELIUM_RUNTIME_DESKTOP_PATH ${
          lib.makeBinPath [
            sway
            wayvnc
          ]
        }
    '';
    postFixup = ''
      patchelf --add-rpath ${lib.makeLibraryPath [ wayland ]} $out/bin/runtime_sandbox
    '';

    meta = {
      mainProgram = "chats_app";
      platforms = [ "x86_64-linux" ];
    };
  }
)
