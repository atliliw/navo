# Navo

English is the default. Use **ZH** or **EN** in the header to switch languages. The browser remembers this preference. Project names, chat history, agent output and file contents stay in their original language. Windows controls the language of native system menus. Keep interface text in English and add translations in `web/locales/zh-CN.json`.

Navo runs Claude Code and Codex in a shared project folder. Assign a lead, request a peer review, and follow the work in a local web interface. The optional delivery mode runs the project's tests before accepting a result.

## Get started

This standalone Rust project depends on `lc-a2a` and `lc-chains` in `../langchainrust/langchainrust/crates/`. Install the Rust toolchain pinned in `rust-toolchain.toml`. For real tasks, install and sign in to the CLI tools you plan to use.

For a fresh checkout, run these commands from an empty parent directory. The second repository supplies the local Rust dependencies.

```powershell
git clone https://github.com/atliliw/navo.git
git clone https://github.com/atliliw/langchainrust.git langchainrust/langchainrust
git -C langchainrust/langchainrust checkout --detach 6ce4ea4df1e75b39da0bb6e1a9d39cadf2263c46
cd navo
cargo test --locked
```

On Windows, double-click `start.cmd` to build the application in `target\debug` and open [the workbench](http://127.0.0.1:8090). The launcher uses the local `workspace` folder. If another application owns port 8090, close it or choose another port on the command line.

```powershell
# Run the desktop service against a trusted project.
cargo run -- serve --workspace "D:\path\to\project" --port 8090

# Run a separate demo without model calls or access to real session data.
cargo run -- serve --mock --workspace .\demo-ws --data-dir .\demo-data --port 8091 --no-open
```

Open [the mock workbench](http://127.0.0.1:8091) manually when using `--no-open`. Mock agents write example files. Use a disposable folder. To shut down the default desktop service, finish or stop active tasks and use the sidebar power button or `stop.cmd`.

## Choose a project

Click **Add project folder** beside **Projects**. The Windows picker opens near the current project. For the bundled workspace, it opens in the directory containing the application folder. Search within the current folder using the upper-right search box, or press **Alt+D** to paste a full path into the address bar.

- Select a project in the sidebar or the header. Use the plus button beside a folder to start a task there.
- Each folder shows five conversations initially. Use **Show more**, search, pin, archive, or restore to organize them. **Recents** spans all projects. Opening a conversation restores its project.
- The overview, board, activity, file browser, and delivery history follow the current project. All projects share profiles, workflows, and the desktop task queue.
- Removing a folder from the sidebar preserves local files and history. Add it again before continuing work there. The startup workspace stays registered.
- Folder selection, pins, archives, and collapsed sections are browser preferences. Drafts stay in the current page and are separate for each project or conversation.

## Manage agents and workflows

1. Open **More → Agents** to register a role. Choose Claude Code or Codex and enter a name and instructions. Leave the model ID empty to use the CLI default. Enabling a role makes it available for assignment. Execution still depends on CLI installation, authentication, and model access.
2. Open **Workflows** to save a lead, an optional reviewer using the other engine, a round limit, and shared instructions. Each agent receives its own role instructions. Both receive the shared instructions. Saving a workflow does not start it.
3. Choose **Use workflow** or select a custom team in **New task**. A template fills in the prompt without submitting it. Press **Enter** to send, **Shift+Enter** for a new line, or **Ctrl+K** for a new task.
4. Open **Task board** to filter by agent and inspect the configuration snapshot, messages, output, and timing. Disabling a profile affects future submissions. Follow-ups use the current configuration.
5. Open **Activity** to see completed turns and reported input and output tokens. A dash means no usage was reported. The display does not estimate cost or add separate cache counters.

Each task binds to a folder at submission. One desktop instance runs tasks sequentially. Other instances and the A2A server use separate queues. Stopping a task leaves existing file changes in place.

A follow-up on a completed task creates a linked record in the same project. The prompt includes up to six earlier exchanges, capped at 12,000 characters. Each turn starts a fresh CLI process. While a task runs, the UI polls for progress every 400 ms. Expand the timeline to inspect output and message handoffs. **Files** shows current disk contents and previews up to 256 KiB per file.

## Verified delivery

Choose **Delivery** or select a runner beside **Verify**. Verification defaults to off for new tasks. Follow-ups inherit the previous setting. The service resolves the runner from its PATH and runs it at the project root.

| Suite | Command |
| --- | --- |
| Cargo | `cargo test --workspace --color never` |
| Node.js | `node --test --test-reporter=tap` |
| Python | `python -m unittest discover -v` |

The Node.js and Python presets use their built-in test runners. Projects that require npm scripts or pytest need a compatible test entry point.

1. The lead implements the request. The hub requires a zero exit code and at least one recognizable passing test.
2. With peer review enabled, the other agent examines the files and evidence. It must return `FINAL: APPROVE` or `FINAL: REVISE` with findings on subsequent lines. Approval triggers a second test run. Solo mode requires one successful check.
3. Failed checks and revision requests go back to the lead. Choose zero to three extra repair attempts. The default is one. This budget replaces the normal workflow round limit. A launch error, timeout, or ambiguous verdict ends the run. Each test run is limited to the shorter of 300 seconds and the configured turn timeout.
4. Expand a check to inspect the log or export the JSON report. Long logs retain only their tail. A passing report covers the checks executed at that time. It cannot establish that the suite covers every requirement.

For the desktop API, include an optional `"delivery":{"suite":"cargo","repairs":1}` field in `POST /api/sessions`. Valid suites are `cargo`, `node`, and `python`. Ordinary collaboration and A2A tasks keep their own execution flow.

## CLI and collaboration protocol

Claude Code leads by default. Use `--lead codex` to switch roles or `--no-peer-review` to run only the lead. Use `--max-rounds` and `--turn-timeout-secs` to bound execution. A round includes up to two CLI invocations.

Both agents work in the same folder. The hub passes prompts through stdin. Agents can use `navo say --run-dir <run> --from claude --to codex --text "Review the changes"`. The recipient gets new messages in its next prompt. An agent can signal `WAIT` or return `FINAL: <answer>`. In review mode, the hub relays an unsubmitted candidate to the reviewer and sends feedback back to the lead. A timeout stops the process. Nonzero exits include the tail of stderr.

Default programs are `claude.cmd` and `codex.cmd` on Windows, and `claude` and `codex` elsewhere.

```text
claude -p --output-format stream-json --verbose --include-partial-messages --permission-mode acceptEdits --allowedTools Bash(*) Read Write Edit Glob Grep --add-dir <workspace>
codex exec --json --skip-git-repo-check --sandbox workspace-write --color never -C <workspace> --output-last-message <file>
```

Override programs with `--claude-bin` or `--codex-bin`. Repeat `--claude-arg` or `--codex-arg` to replace the corresponding argument list.

## Optional A2A service

Start the A2A 1.0.1 JSON-RPC service and submit a task from another terminal.

```powershell
cargo run -- a2a --workspace "D:\path\to\project" --port 8080
cargo run -- task --endpoint http://127.0.0.1:8080 "Fix the failing test and explain the changes"
```

The agent card is at `/.well-known/agent-card.json`. Configure a bearer token with `--auth-token` or `AGENT_HUB_TOKEN`. A non-loopback bind requires a token. The desktop UI binds only to 127.0.0.1.

## Storage and trust

The default data directory is `%USERPROFILE%\.agent-hub-desktop`. Override it with `--data-dir`. The service stores projects in `projects.json`, profiles and workflows in `registry.json`, and session snapshots in `sessions/<id>.json`. Each project stores transcripts, mailbox files, and final results under `.agent-hub/runs/<run-id>/`.

Use trusted projects only. Agents can run shell commands and modify files. Verification executes project code on your machine. Settings and logs are plain text, and repair or review prompts may include log excerpts. Keep credentials out of prompts, role instructions, messages, and test output.

## Development

Run `cargo test --locked` with a TAP-capable Node.js on PATH. The integration tests use mock agents and real local test processes. They do not require model credentials.

See the [feature plan](docs/FEATURE_PLAN.md) for product scope and the [implementation plan](docs/EXECUTION_PLAN.md) for module responsibilities, API routes, and test coverage.
