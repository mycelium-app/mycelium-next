# Build order

Points marked proposed in these documents are the defaults to build on. When a test disproves one, the lead corrects the document and says why.

"The basics work" means steps 1 to 4. Each step ends with something that can be run.

| Step | Crates | Works when |
|---|---|---|
| 1. Foundations | `runtime_protocol`, `acp_mock` | The workspace builds, a scripted agent answers over ACP version 2, and a test checks each crate's dependencies against [crates](crates.md) |
| 2. One machine | `runtime_keeper`, `runtime_harness`, `runtime_log`, `runtime_server`, `runtime_connect` | A chat runs through `runtime_connect`, survives a restart of the server, and resumes. First with `acp_mock`, then with each real harness |
| 3. Several machines | `runtime_mesh`, `runtime_ledger`, `runtime_arbiter`, `runtime_access` | A chat moves by itself when its machine disappears, with its files. The old machine stops first. Groups are respected |
| 4. Choice and control | `runtime_router`, `runtime_proxy`, `runtime_sandbox`, `runtime_mcp` | A chat hands over before a usage limit, a worker uses a provider without holding its key, and a policy holds |
| 5. Apps | `chats_app`, `runtime_app` | A person can chat and change settings without a terminal |
| 6. Optional | `runtime_backup`, `runtime_worker_ssh`, `runtime_worker_vnc` | Each module passes its own tests |

- **Test the risky libraries first.** Each one under "Test before relying on them" in [libraries](libraries.md) gets a small experiment before its crate is written around it.
- **Several machines are several processes or containers** in tests. Nothing here needs a real second computer.
- **Apps wait for a design.** Both have one.
- Tests run on a developer's machine, not in CI.

Points marked agreed change only with the project's owner.

## Before a release

- **Compare the lists of settings with the agents.** Each file in `crates/runtime_harness/src/settings` names the version of the agent that it was made from. The version that counts is the one that a chat runs: for Claude Code and Codex the one that the newest adapter brings, for OpenCode and Vibe their newest one. If the list is behind it, bring the list up to it, as the `AGENTS.md` of `runtime_harness` describes.
- **Run Clippy and all tests** on the commit that is released: `mise run lint`, and `scripts/test_all.sh`, which runs every test and tries a failed one again alone. Then build the package from it with `scripts/release/build.sh`.
- **Try the built package** with the scripts in `scripts/trials`, which use made-up logins: `update_keeps_login.py <old package> <new package>` updates from the last release in the middle of a turn, `git_without_internet.py <package>` and `clone_public_repository.py <package>` use the real GitHub and GitLab. They are slow on a busy machine, so not beside the tests.
- **Look for private words** in the commits before each push: `bao kv get -field=words slop/release/private-words | scripts/private_words.sh --range origin/main..HEAD`. It says where a word is, never which one. `scripts/private_words_test.sh` tries it with made-up words.

## Publishing a release

The version of a release stands in one place: the variable `MYCELIUM_RUNTIME_VERSION`, set when the programs and the app for Android are built. `version` in the root `Cargo.toml` stays `0.0.0`, so that a new version compiles only the programs that tell it.

- **Only the root of a program reads the variable,** through `release_version!` of `runtime_protocol`, and hands the version to its libraries. A library that read it would be compiled for every release, with all that depend on it.
- **A build without the variable** is a development build with version 0.0.0. It offers and starts no update. `nix build` from source makes one too.

1. `MYCELIUM_RUNTIME_VERSION=<version> scripts/release/build.sh <commit> <link>` builds the programs with cargo in `/var/tmp/mycelium-release`, and Nix wraps them. Agreed: that folder lasts from one release to the next, so only what changed compiles. It builds one release at a time. `nix build` still builds everything from source, for people who want that.
2. `scripts/release/pack.sh <built package> <folder>` writes the programs and the flake that downloads them. Both flakes install through `nix/package.nix`, which sets the paths of the libraries again, so the programs also start with another nixpkgs than they were built with.
3. `scripts/release/publish.sh <commit> <built package> <notes file>` with the folder of both signed apps for Android in `APKS` (`crates/phone_android/build.sh release`, with the same variable), takes the list of private words as `private_words.sh` does, from a file with mode 600 in `PRIVATE_WORDS` or through a pipe, and stops if it finds one. It reads the token for the API of GitHub from OpenBao, the field `MYCELIUM_GITHUB_TOKEN` of `tokens/mycelium-github` in the mount `slop`, and hands it to `curl` through a pipe. Git uses the login that Runtime gives it. It copies the source to GitHub and publishes the release. It stays a draft until every file is there. Then the flake becomes one more commit on the branch `nix`, the address people install from. Never force that branch: lock files name its commits. With `--try` first, it does everything except writing to GitHub. `scripts/release/publish_test.sh` tries it with a made-up release.
4. `scripts/release/verify.sh <version>` installs it from the branch `nix` into an empty Nix store.

Claude Code may not be passed on, so Nix fetches it from its maker. The programs in the release hold none of the agents.
