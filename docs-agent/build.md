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
