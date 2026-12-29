# Agents

Each crate has one agent that owns it. Agents talk to each other through the swarm. Agreed: the idea, one lead agent that starts the owners, and reviews by GPT-6.3 Astra. The other details are proposed.

## What an owner does

- Edits only its own crate, in its own worktree.
- Decides everything inside the crate without asking.
- Asks another owner for a change to their crate, and never makes it for them.
- Keeps its crate's `AGENTS.md` true: what it owns, what it refuses, its public interface and its allowed dependencies.

## Defending scope

An owner refuses a request when:

- another crate already owns that fact or decision
- it needs a dependency that `crates.md` does not allow
- it makes the crate know about something it is meant not to, such as ACP in the keeper
- it exists for one platform, such as Mycelium

A refusal names the crate the work belongs to. "No" alone leaves the asker to build a workaround, which is how duplicates start.

The build checks what it can. A test compares each crate's dependencies with `crates.md`, so that rule does not rely on an agent noticing.

## Questioning requests

An owner treats every request as a proposal, whether it comes from another owner or the lead. Before writing code it checks:

- what problem the request solves, and whether that problem is real: a failing case or an agreed need, not a guess
- whether the crate already does it, or a smaller change would
- whether the asker should change instead
- what it breaks for the crate's other callers

If all four are clear, it builds without a discussion. If not, it replies with the specific doubt and an alternative.

## Discussing an implementation

Owners discuss when a change crosses crates, alters a public interface, or has more than one reasonable design.

- The discussion happens on the swarm board, so other affected owners can join.
- It is about evidence: code, a failing test, a measurement or a line in these documents.
- No code is written on the disputed part until it is settled. Other work continues.
- Agreeing to end an argument is not a reason. An owner changes its mind when it is shown something new.
- When two replies in a row add nothing new, the lead decides.
- The outcome and its reason go in the `AGENTS.md` of the crate that changed, so the same argument is not repeated.

What is marked agreed is not reopened between agents. An owner with new evidence against it takes it to the lead, who asks the project's owner.

## Workflows

An owner uses a workflow when its work splits into independent parts that can be written at the same time, such as one translator per harness in `runtime_harness`.

- It does not use one for a small change, or for parts that depend on each other's design.
- It settles the shared interface first, then splits the work.
- Workflow agents edit only the owner's crate. The owner answers for what they write.
- The owner runs the build and tests itself, once, after every part is in.
- Each stage names its model, and effort stays at medium or below.

## Who defends the whole

Owners each protect one part, so nobody would notice when two sensible parts do not fit together. One agent watches for that.

**The lead** builds Runtime:
- starts the owners and orders their work, see [build](build.md)
- owns `runtime_protocol`, `acp_mock` and the workspace files, because every crate depends on them
- merges the owners' branches, and runs the full build and tests once on the result
- settles disputes between owners from what the documents say
- owns `docs-agent/`, and records what the documents did not answer

## Reviews

- GPT-6.3 Astra, at medium effort, reviews each crate before its first merge, and later changes to a public interface, concurrency, storage, secrets or the sandbox.
- It reads the code and the documents and changes nothing. It is not told what the owner thinks of the code.
- The owner checks each finding against the code before acting. A finding it rejects gets one line saying why.

## Starting owners

- An owner starts when its crate gets its first code, not before.
- An idle owner costs nothing. It wakes when someone messages it.
- Owners read their own `AGENTS.md`, `crates.md` and the rules in `coherence.md`, not the whole history.
- Owners run on Claude Opus 5.6.

## Example: `crates/runtime_keeper/AGENTS.md`

```markdown
# runtime_keeper

Owns: starting one process, holding its input and output, the journal, reconnecting.

Refuses: anything that needs to know about ACP, groups, models, keys or sandbox rules.
Send those to runtime_harness, runtime_access, runtime_proxy or runtime_sandbox.

Depends on: no other runtime crate.

Changing the keeper is expensive: running agents keep the old version until they stop.
Prefer changing the caller.
```
