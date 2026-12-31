# nix build -f nix/trials claude
# nix build -f nix/trials login
# nix build -f nix/trials login --argstr parts "codex vibe opencode probes renewal"
# nix build -f nix/trials namespaces
# nix build -f nix/trials sandbox
# nix build -f nix/trials service
{
  parts ? "",
  package ? "",
}:
let
  flake = builtins.getFlake "git+file://${toString ../..}";
  system = "x86_64-linux";
  pkgs = import flake.inputs.nixpkgs {
    inherit system;
    config.allowUnfreePredicate = package: pkgs.lib.getName package == "claude-code";
  };
  inherit (flake.inputs.nixpkgs-stable.legacyPackages.${system}) opencode;

  runtime =
    if package == "" then flake.packages.${system}.default else builtins.storePath package;

  machine = {
    virtualisation.memorySize = 3072;
    virtualisation.cores = 2;
    users.users.sam = {
      isNormalUser = true;
      uid = 1000;
      linger = true;
      extraGroups = [ "shared" ];
    };
    users.groups.shared = { };
    environment.systemPackages = [ pkgs.nono ];
  };

  trial =
    name: extra: script:
    pkgs.testers.runNixOSTest {
      name = "runtime-trial-${name}";
      nodes.machine.imports = [
        machine
        extra
      ];
      testScript = script;
      skipLint = true;
      skipTypeCheck = true;
    };

  certificates = pkgs.runCommand "stand-in-certificates" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir $out
    cd $out
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Stand-in CA" \
      -keyout ca.key -out ca.pem \
      -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
    openssl req -newkey rsa:2048 -nodes -subj "/CN=stand-in" -keyout server.key -out server.csr
    cat > extensions <<END
    basicConstraints=critical,CA:FALSE
    keyUsage=critical,digitalSignature,keyEncipherment
    extendedKeyUsage=serverAuth
    subjectKeyIdentifier=hash
    authorityKeyIdentifier=keyid
    subjectAltName=${pkgs.lib.concatMapStringsSep "," (site: "DNS:${site}") sites}
    END
    openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 \
      -extfile extensions -out server.pem
  '';

  sites = [
    "api.anthropic.com"
    "api.mistral.ai"
    "api.openai.com"
    "auth.mistral.ai"
    "auth.openai.com"
    "chatgpt.com"
    "console.mistral.ai"
    "models.dev"
    "opencode.ai"
    "platform.claude.com"
  ];

  provider = address: {
    networking.hosts.${address} = sites;
    security.pki.certificateFiles = [ "${certificates}/ca.pem" ];
    systemd.services.provider = {
      wantedBy = [ "multi-user.target" ];
      after = [ "network-addresses-lo.service" ];
      serviceConfig.StateDirectory = "provider";
      script = ''
        exec ${pkgs.python3}/bin/python3 -I ${./provider.py} ${certificates} /var/lib/provider/asked ${address}
      '';
    };
  };

  /**
    Runs `command` with "in-session", "no-session" and "refused": in a systemd user
    session, outside one, and where the machine refuses namespaces.
  */
  places =
    command: packages:
    let
      service = {
        path = [
          pkgs.bash
          pkgs.bubblewrap
          pkgs.coreutils
          pkgs.nono
        ]
        ++ packages;
        serviceConfig.Type = "oneshot";
        serviceConfig.TimeoutStartSec = 1200;
      };
      as-sam = service // {
        serviceConfig = service.serviceConfig // {
          User = "sam";
        };
      };
    in
    {
      boot.kernel.sysctl."vm.panic_on_oom" = pkgs.lib.mkForce 0;
      systemd.user.services.in-session = service // {
        script = "${command} in-session";
      };
      systemd.services.no-session = as-sam // {
        script = "${command} no-session";
      };
      systemd.services.refused = as-sam // {
        script = "${command} refused";
      };
    };

  in-each-place = ''
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("user@1000.service")
    broken = []
    def trial(name, start):
        status, output = machine.execute(start + " 2>&1", timeout=1300)
        print(output)
        if status != 0:
            broken.append(name)
            print(machine.execute("journalctl --no-pager _UID=1000 | tail -80")[1])
    trial("in-session", "su - sam -c 'XDG_RUNTIME_DIR=/run/user/1000 systemctl --user start in-session.service'")
    trial("no-session", "systemctl start no-session.service")
    machine.succeed("sysctl -w user.max_user_namespaces=0")
    trial("refused", "systemctl start refused.service")
  '';
in
{
  service =
    trial "service"
      {
        imports = [ flake.nixosModules.default ];
        services.mycelium-runtime.enable = true;
        systemd.user.services.mycelium-runtime.environment.SSH_AUTH_SOCK = "%t/ssh-agent";
        virtualisation.diskSize = 8192;
        environment.systemPackages = [ runtime ];
      }
      ''
        def as_sam(command):
            return f"su - sam -c 'XDG_RUNTIME_DIR=/run/user/1000 {command}'"

        server = "/run/user/1000/mycelium-runtime/server.sock"
        machine.wait_for_unit("user@1000.service")
        machine.wait_for_unit("mycelium-runtime.service", "sam")
        machine.wait_until_succeeds(f"test -S {server}")
        first = machine.succeed(as_sam("systemctl --user show mycelium-runtime -p MainPID --value")).strip()
        variables = machine.succeed(f"tr '\\0' '\\n' < /proc/{first}/environ").splitlines()
        path = next(line for line in variables if line.startswith("PATH="))
        for place in ("/run/wrappers/bin", "/home/sam/.nix-profile/bin", "/etc/profiles/per-user/sam/bin", "/run/current-system/sw/bin"):
            assert place in path.removeprefix("PATH=").split(":"), path
        assert "SSH_AUTH_SOCK=/run/user/1000/ssh-agent" in variables, variables

        status, output = machine.execute(as_sam("runtime_server") + " 2>&1")
        assert status == 1 and "already running" in output, (status, output)
        machine.succeed(f"kill -KILL {first}")
        machine.wait_until_succeeds(as_sam("systemctl --user is-active mycelium-runtime") + f" && test $(pgrep -u sam -o -x '[.]runtime_server') != {first}")
        machine.succeed("pkill -u sam -x '[.]runtime_server'")
        machine.wait_until_fails(as_sam("systemctl --user is-active mycelium-runtime"))
        machine.sleep(5)
        machine.fail(as_sam("systemctl --user is-active mycelium-runtime"))
        machine.fail(as_sam("systemctl --user is-failed mycelium-runtime"))
      '';

  claude = pkgs.runCommand "runtime-trial-claude" { } ''
    mkdir chats
    ${pkgs.python3}/bin/python3 -I ${./claude.py} ${pkgs.claude-code}/bin/claude ${certificates} \
      "$PWD/chats" | tee $out
  '';

  login =
    trial "login"
      {
        imports = [ (provider "127.0.0.2") ];
        virtualisation.diskSize = 4096;
        environment.systemPackages = [
          pkgs.codex-acp
          pkgs.curl
          pkgs.jq
          pkgs.mistral-vibe
          opencode
        ];
      }
      ''
        machine.wait_for_unit("provider.service")
        machine.wait_for_open_port(443, "127.0.0.2")
        status, output = machine.execute(
            "su - sam -c '${pkgs.python3}/bin/python3 -I ${./login.py} ${certificates}/ca.pem ${../../crates/runtime_harness/src/choose_port.js} ${parts}' 2>&1",
            timeout=2400,
        )
        print(output)
        machine.copy_from_vm("/home/sam/report")
        machine.copy_from_vm("/var/lib/provider/asked", "report")
        assert status == 0, "the trial itself broke"
      '';

  namespaces =
    trial "namespaces"
      {
        imports = [ (places "${pkgs.python3}/bin/python3 -I ${./namespaces.py}" [ ]) ];
        systemd.tmpfiles.rules = [ "d /srv/shared 0770 root shared" ];
      }
      (
        in-each-place
        + ''
          print(machine.execute("cat /home/sam/report/*")[1])
          machine.copy_from_vm("/home/sam/report")
          assert not broken, f"these parts of the trial broke: {broken}"
        ''
      );

  sandbox =
    let
      policy = ../../crates/runtime_sandbox/tests/isolated.json;
      command = pkgs.writeShellScript "try-sandbox" ''
        exec ${pkgs.python3}/bin/python3 -I ${./sandbox.py} "$1" ${policy}
      '';
    in
    trial "sandbox"
      {
        imports = [
          (provider "192.0.2.7")
          (places command [
            runtime
            pkgs.curl
            pkgs.sway
            pkgs.util-linux
            pkgs.wayland-utils
            pkgs.wayvnc
          ])
        ];
        virtualisation.diskSize = 8192;
        networking.interfaces.lo.ipv4.addresses = [
          {
            address = "192.0.2.7";
            prefixLength = 32;
          }
        ];
      }
      (
        ''
          machine.wait_for_unit("provider.service")
          machine.wait_for_open_port(443, "192.0.2.7")
        ''
        + in-each-place
        + ''
          assert not broken, f"failed: {broken}"
        ''
      );
}
