# LangChainRust 0.38.0 feature plan for Navo

## Goal

Give Claude Code and Codex one task, let them work in a shared folder, and return an answer with a trace of the work. Local CLI processes make the model calls. A human or another agent can submit a request.

## Original A2A workflow

The proposal used `navo serve` for the A2A server. The desktop release moved the A2A entry point to `navo a2a` and reserved `serve` for the workbench.

1. Start the A2A service. Discover its agent card and submit JSON-RPC requests to `POST /`.
2. Ask the hub to inspect a directory and fix a failing test.
3. Claude Code investigates and edits files. It can use `say` to ask Codex for feedback. Codex inspects the shared files, contributes changes, and replies. Claude Code summarizes the outcome with `FINAL:`.
4. Poll `tasks/get` or use `navo task` to wait for the answer. Inspect the files, transcript, and mailbox to trace the work.

## Scope and acceptance criteria

| ID | Capability | Acceptance check |
| --- | --- | --- |
| H01 | A2A entry point | Publish a version 1.0.1 agent card and JSON-RPC interface. Support task submission, waiting, and optional bearer authentication. |
| H02 | CLI adapter | Run `claude -p` and `codex exec`. Allow overrides for the programs, arguments, workspace, and turn timeout. Stop timed-out processes and report nonzero exits. |
| H03 | Agent messages | Use atomic files in each run directory. Support `say` and `inbox`. Deliver new messages in the recipient's next prompt. |
| H04 | Collaboration loop | Alternate the lead and reviewer, handle `FINAL:` and `WAIT`, and stop at the configured round limit. Return the best available answer in ordinary mode. |
| H05 | Shared work and audit trail | Use one working directory for both CLIs. Retain the transcript, messages, and result. Keep credentials out of prompts and logs. |
| H06 | Model-free testing | Exercise shared files, relayed messages, A2A HTTP, timeouts, and CLI failures through the built-in mock agent. |

The original scope excluded a full web interface, distributed storage, production access control, and a separate model API. Each CLI remains responsible for its own tools.

The initial acceptance plan called for `cargo test -p lc-agent-hub`, a mock A2A task producing a lead summary, files from both agents, and messages in both directions. Errors and timeouts should put the A2A task in the failed state. The proposed release documentation included README, usage guides, and feature pages.

## Desktop implementation

The delivered project is a standalone application named `navo`. It uses a pinned Git revision of LangChainRust. Run `cargo test` from the project root.

- `navo serve` starts a loopback-only desktop interface on port 8090 by default. Use `--port` to change the port or `--no-open` to suppress browser launch.
- The sidebar groups conversations by project. The central timeline shows turns, messages, and results. The file drawer opens previews and transcripts.
- `--data-dir` defaults to `%USERPROFILE%\.agent-hub-desktop`. Session records retain the task, status, configuration, events, output, and run directory.
- With review enabled, the hub relays a lead candidate to the reviewer even if the lead sends no message. The lead can then incorporate the review.
- Verified delivery adds local tests, bounded repairs, and an optional independent review followed by a retest. Ordinary sessions remain separate.
- The A2A service stays available through `navo a2a`. Use `--mock` for model-free development.

The original desktop milestone recorded three unit tests, five integration tests, and a smoke test with Claude Code 2.1.358 and Codex 0.177.4. Those results describe the initial release. See the [implementation plan](EXECUTION_PLAN.md) for the current modules and verification steps.
