#!/usr/bin/env bash
# publish_test.sh: tries publish.sh with a made-up release, token and GitHub on this machine.
# needs: what publish.sh needs, without bao and pack.sh, and python3
set -euo pipefail
here=$(realpath "$(dirname "$0")")
work=$(mktemp -d)
server=''
trap '[ -z "$server" ] || kill "$server"; rm -rf "$work"' EXIT
token=made-up-token-0123456789
version=1.2.3
site=$work/site/mycelium-app/mycelium-next.git
mkdir -p "$work"/{bin,tmp,files,apks,package/bin,site/mycelium-app,github}
export TMPDIR=$work/tmp GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=Sam GIT_AUTHOR_EMAIL=sam@example.com
export GIT_COMMITTER_NAME=Sam GIT_COMMITTER_EMAIL=sam@example.com

cat > "$work/github.py" <<'END'
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlparse

folder, token = sys.argv[1], sys.stdin.read()
releases = {}

class GitHub(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status, body):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def answer(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        address = urlparse(self.path)
        path = address.path.removeprefix("/repos/mycelium-app/mycelium-next/releases")
        if "/releases/download/" in path:
            with open(f"{folder}/{path.rsplit('/', 1)[1]}", "rb") as file:
                return self.reply(200, file.read())
        if self.headers.get("Authorization") != f"Bearer {token}":
            return self.reply(401, b'{"message": "Bad credentials"}')
        if path == "/generate-notes":
            if os.path.exists(f"{folder}/read-only"):
                return self.reply(403, b'{"message": "Resource not accessible"}')
            return self.reply(200, b"{}")
        if self.command != "GET":
            with open(f"{folder}/writes", "a") as file:
                file.write(f"{self.command} {path}\n")
        if self.command == "GET":
            result = list(releases.values())
        elif self.command == "DELETE":
            releases.pop(path[1:])
            return self.reply(204, b"")
        elif path == "":
            number = str(len(releases) + 7)
            result = releases[number] = {**json.loads(body), "id": int(number)}
        elif path.endswith("/assets"):
            name = parse_qs(address.query)["name"][0]
            with open(f"{folder}/{name}", "wb") as file:
                file.write(body)
            result = {"name": name, "state": "uploaded"}
        else:
            result = releases[path[1:]]
            result.update(json.loads(body), html_url="https://github.com/published")
        self.reply(200, json.dumps(result).encode())

    do_GET = do_POST = do_PATCH = do_DELETE = answer

server = HTTPServer(("127.0.0.1", 0), GitHub)
print(server.server_port)
sys.stdout.close()
server.serve_forever()
END
mkfifo "$work/ready"
python3 -I "$work/github.py" "$work/github" < <(printf %s "$token") > "$work/ready" &
server=$!
read -r port < "$work/ready"

cat > "$work/bin/curl" <<END
#!$BASH
{ printf '%s\n' "\$@"; env; } >> "$work/seen"
local=http://127.0.0.1:$port
arguments=("\${@/#https:\/\/api.github.com/\$local}")
arguments=("\${arguments[@]/#https:\/\/uploads.github.com/\$local}")
arguments=("\${arguments[@]/#https:\/\/github.com/\$local}")
PATH=\${PATH#*:} exec curl "\${arguments[@]}"
END
cat > "$work/bin/bao" <<END
#!$BASH
{ printf '%s\n' "\$@"; env; } >> "$work/seen"
case "\$*" in
  "read -format=json slop/subkeys/tokens/mycelium-github") cat "$work/subkeys" ;;
  "kv get -mount=slop -field=MYCELIUM_GITHUB_TOKEN tokens/mycelium-github") cat "$work/token" ;;
  *) exit 1 ;;
esac
END
cat > "$work/bin/git" <<END
#!$BASH
{ printf '%s\n' "\$@"; env; } >> "$work/seen"
PATH=\${PATH#*:} exec git "\$@"
END
chmod +x "$work/bin"/*
printf %s "$token" > "$work/token"

root=$work/source
mkdir -p "$root/scripts/release" "$root/nix/portable/bin"
cp "$here/publish.sh" "$root/scripts/release/"
cp "$here/../private_words.sh" "$root/scripts/"
echo '[]' > "$root/nix/portable/tools.json"
echo '[Unit]' > "$root/nix/portable/mycelium-runtime.service"
echo tool > "$root/nix/portable/bin/tool"
git -C "$root" init -q -b main
git -C "$root" add -A
git -C "$root" commit -q -m source
git init -q --bare -b main "$site"
git clone -q "$site" "$work/first" 2> /dev/null
git -C "$work/first" commit -q --allow-empty -m first
git -C "$work/first" push -q origin HEAD:main

for program in runtime_server runtime_arbiter; do
  printf '#!/bin/sh\necho "%s %s"\n' "$program" "$version" > "$work/package/bin/$program"
  chmod +x "$work/package/bin/$program"
done
name=mycelium-runtime-$version
mkdir -p "$work/$name"/{tools,share/mycelium-runtime} "$work/mycelium-next"
cp -r "$work/package/bin" "$work/$name/bin"
cp -r "$root/nix/portable/bin" "$work/$name/tools/bin"
cp "$root"/nix/portable/{tools.json,*.service} "$work/$name/share/mycelium-runtime"
echo '{ }' > "$work/mycelium-next/flake.nix"
for archive in "$name-x86_64-linux" "$name-portable-x86_64-linux"; do
  tar -C "$work" -cJf "$work/files/$archive.tar.xz" "$name"
done
tar -C "$work" -czf "$work/files/mycelium-next-flake.tar.gz" mycelium-next
(cd "$work/files" && sha256sum "$name-portable-x86_64-linux.tar.xz" \
  > "$name-portable-x86_64-linux.tar.xz.sha256")
echo "$version" > "$work/files/latest"
python3 -I - "$work/apks" "$version" <<'END'
import sys, zipfile
for app in ["mycelium-chats.apk", "mycelium-workspaces.apk"]:
    with zipfile.ZipFile(f"{sys.argv[1]}/{app}", "w") as file:
        file.writestr("AndroidManifest.xml", f"\0\0{sys.argv[2]}\0".encode("utf-16-le"))
END
echo "What is new" > "$work/notes"

publish() {
  code=0
  said=$(PATH=$work/bin:$PATH FILES=$work/files APKS=$work/apks \
    GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="url.$work/site/.insteadOf" \
    GIT_CONFIG_VALUE_0=https://github.com/ \
    "$root/scripts/release/publish.sh" "$@" main "$work/package" "$work/notes" \
    2>&1 <<< harvest-moon) || code=$?
}

expect() {
  [ "$code" = "$2" ] || { echo "BAD $1: it ended with $code and said: $said"; exit 1; }
  [[ $said == *"$3"* ]] || { echo "BAD $1: it said: $said"; exit 1; }
  if grep -qF "$token" "$work/seen" || [[ $said == *"$token"* ]]; then
    echo "BAD $1: the token is in an argument, a variable or what it said"
    exit 1
  fi
  [ -z "$(ls -A "$TMPDIR")" ] || { echo "BAD $1: it left files"; exit 1; }
}

expect_untouched() {
  [ ! -e "$work/github/writes" ] || { echo "BAD $1: it wrote to GitHub"; exit 1; }
  [ "$(git -C "$site" for-each-ref)" = "$before" ] || { echo "BAD $1: it pushed"; exit 1; }
  echo "ok  $1"
}

before=$(git -C "$site" for-each-ref)
echo '{"data": {"subkeys": {"other": null}}}' > "$work/subkeys"
publish
expect "without the field it stops" 1 'has no field MYCELIUM_GITHUB_TOKEN'
expect_untouched "without the field it stops before it writes"
mv "$work/subkeys" "$work/away"
publish
expect "without OpenBao it stops" 1 "OpenBao does not show tokens/mycelium-github"
expect_untouched "without OpenBao it stops before it writes"
echo '{"data": {"subkeys": {"MYCELIUM_GITHUB_TOKEN": null}}}' > "$work/subkeys"
touch "$work/github/read-only"
publish
expect "a token that may only read is refused" 1 "GitHub answered 403: Resource not accessible"
expect_untouched "a token that may only read stops it before it writes"
rm "$work/github/read-only"
publish --try
expect "a trial lists the files" 0 "$name-x86_64-linux.tar.xz"
expect "a trial says so" 0 "Nothing was written to GitHub"
expect_untouched "a trial does everything except writing"

publish
expect "a release is published" 0 "https://github.com/published"
for file in "$work"/files/* "$work"/apks/*; do
  cmp "$file" "$work/github/$(basename "$file")"
done
[ "$(git -C "$site" rev-parse 'main^{tree}')" = "$(git -C "$root" rev-parse 'main^{tree}')" ]
[ "$(git -C "$site" show nix:flake.nix)" = '{ }' ]
echo "ok  a release has every file, the source and the flake"
writes=$(wc -l < "$work/github/writes")
publish
expect "a second run finds it published" 0 "is published already"
[ "$(wc -l < "$work/github/writes")" = "$writes" ]
echo "ok  a second run changes nothing"
