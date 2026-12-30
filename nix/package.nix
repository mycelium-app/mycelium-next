{
  lib,
  stdenv,
  autoPatchelfHook,
  aws-lc,
  bubblewrap,
  makeWrapper,
  makeDesktopItem,
  copyDesktopItems,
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
  programs,
  manifests,
  version,
  built,
}:

let
  agents = [
    claude-agent-acp
    codex-acp
    mistral-vibe
    opencode
  ];
  apps = map (
    manifest:
    let
      app = lib.importJSON manifest;
    in
    app
    // {
      inherit manifest;
      window = "${lib.removeSuffix "_server" app.server}_app";
    }
  ) manifests;
  windows = [
    "chats_app"
    "runtime_app"
  ]
  ++ map (app: app.window) apps;
in
stdenv.mkDerivation {
  pname = "mycelium-runtime";
  inherit version;
  src = programs;

  nativeBuildInputs = [
    autoPatchelfHook
    copyDesktopItems
    makeWrapper
  ];
  buildInputs = [
    aws-lc
    fontconfig
    freetype
    libxkbcommon
    sqlite
    stdenv.cc.cc.lib
  ];
  appendRunpaths = lib.makeLibraryPath [ wayland ];

  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;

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

  installPhase = ''
    runHook preInstall
    install -D -m 755 -t $out/bin bin/*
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
    runHook postInstall
  '';

  meta = {
    mainProgram = "chats_app";
    platforms = [ "x86_64-linux" ];
  };
}
