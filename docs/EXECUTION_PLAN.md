# Navo implementation plan

## Configuration and dependencies

The original plan proposed a workspace crate for LangChainRust. The desktop application is a standalone package that uses path dependencies on lc-a2a with Axum and lc-chains. It also uses Clap derive, Tokio, Serde, serde_json, UUID, async-trait and anyhow. The Windows GNU toolchain is pinned in rust-toolchain.toml. The local Cargo configuration points to D:/rust-target. The launcher explicitly builds into target.

In src/config.rs, AgentCliConfig stores a program and its arguments. Claude Code reads the prompt in print mode and receives the workspace as an allowed directory. Codex uses exec with workspace-write, the workspace as its working directory and an output file for the last message. Substitute workspace and output paths at runtime. HubConfig supplies both agents, workspace, round and timeout limits, authentication, bind address and port. Allow CLI overrides and direct configuration in tests.

## Messages and turns

In src/mailbox.rs, store each AgentMessage with an ID, sender, recipient, text and creation time in milliseconds. Write messages to <workspace>/.agent-hub/runs/<run_id>/messages/<uuid>.json using a temporary file and atomic rename. Read the mailbox after writes and sort by timestamp and ID. The say and inbox commands share this implementation.

In src/agent.rs, start each turn in the project directory. Keep the AGENT_HUB_ environment variables for RUN_DIR, AGENT, PEER, WORKSPACE, TASK and HELPER. Pass the task, workspace, peer, helper usage and FINAL/WAIT conventions in the English prompt. Use kill_on_drop and a Tokio timeout. Report timeout errors and the tail of stderr on a failed exit. Prefer the last-message file when configured and otherwise use stdout. Extract the text following a case-insensitive FINAL marker or preserve the full response if absent.

## Coordination

In src/orchestrator.rs, CollaborativeChain implements BaseChain. Read the task from input, create the run directory and return the answer as output.

1. Alternate the lead and reviewer for up to twice max_rounds in paired mode.
2. Deliver new messages before each turn. Append responses and messages to transcript.md.
3. Continue when an agent sends work to its peer. Keep the lead's final response when review is complete and no messages remain. At the limit, use the latest lead answer or last available output with an explanation.
4. Record failures in the transcript and propagate execution errors to the A2A task.
5. Save result.txt and transcript.md. Emit CollaborationEvent updates for turns, messages, completion and failure through the observed task APIs.

## Desktop and protocol

In src/app.rs, serve embedded HTML, styles, scripts and translations on loopback. SessionStore uses a mutex and atomic JSON snapshots. Update session state from events. Canonicalize file paths, check project boundaries and cap previews at 256 KiB. Provide the original transcript.

In src/server.rs, wrap the chain in an A2AServer. Advertise the orchestrate skill over JSON-RPC and support bearer authentication. Require a token outside loopback.

The desktop release uses navo serve for the browser workbench and navo a2a for the protocol server. The task command sends a user message and waits for completion. The say command writes a message and inbox prints JSON. The hidden mock-agent command supports collaboration, echo, sleep and failure scenarios.

## Verification and documentation

Run cargo test. Check shared files and two-way messages, the transcript, HTTP completion and agent card, timeout handling, mailbox round trips and failed CLI exits. Exercise desktop session creation, event polling, file previews and transcripts with mock agents before a live smoke test. The initial live test used Claude Code, Codex and Claude Code in sequence and returned pong.

Keep the README and feature plan aligned with CLI usage, agent permissions, workspace boundaries, authentication and timeouts. The original 0.38 proposal also called for release notes and usage guides in the framework repository. Desktop development does not require changes to that repository.
