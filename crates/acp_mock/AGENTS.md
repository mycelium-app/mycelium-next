# acp_mock

Owns: a pretend agent that speaks ACP version 2 over stdin and stdout and does
what a script says. For tests only. Owned by the lead.

Refuses: real models, logins, and behaviour no test needs yet.

Depends on: no runtime crate.

## Use it in a test

Add `acp_mock` as a dev-dependency. `acp_mock::binary()` builds the program and
returns its path.

    acp_mock --script script.json --sessions folder

- `--script`: what each prompt does. Without it, or after its last turn, the
  agent answers `Echo: <prompt>`. See `Script` and `Step` in `src/script.rs`.
- `--sessions`: where sessions are kept, so that another process can resume
  them. Without it they end with the process.

    { "turns": [ [ { "say": { "text": "one two three", "pause_ms": 20 } },
                   { "ask": { "title": "Run the tests" } },
                   { "crash": { "code": 1 } } ] ] }
