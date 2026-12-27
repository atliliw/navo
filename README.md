# Navo

**Did the fix pass the original tests?** Navo checks the files that existed before an edit and shows the current and original results side by side when those tests change. Use it with Claude Code, Codex or your editor. [Try the free-shipping example](docs/ORIGINAL_TESTS.md) with Node.js and no model credentials.

The first launch uses Simplified Chinese for Chinese browser locales and English otherwise. Use **ZH** or **EN** in the header to switch languages. The browser remembers this preference. Project names, chat history, agent output and file contents stay in their original language. Windows controls the language of native system menus. Keep interface text in English and add translations in `web/locales/zh-CN.json`.

Navo runs Claude Code and Codex in a shared project folder. Assign a lead, request a peer review, and follow the work in a local web interface. The optional delivery mode runs the project's tests before accepting a result.

## Get started

### Windows x64 preview

If you have the preview ZIP, extract it and double-click `navo.exe`. It opens the loopback workbench on port 18090. The preview uses its own workspace, history and browser profile under `%LOCALAPPDATA%\Navo`. Reopen it by double-clicking again. Use the sidebar power button to stop it. This build does not require Rust.

In **Overview**, choose **Run example**. Navo runs a fixed Node.js example in a temporary folder through the local verification engine. Each patch passes its own tests. Only the second passes the original tests. Expand either report to see the runner output. With no Node.js installation, **View recorded results** displays a labeled previous run. This example does not sign in to models, run an agent, edit projects or create conversations.

To build the archive on Windows, use the pinned toolchain and run `./scripts/package.ps1` from PowerShell. It writes the archive to `dist/` and prints its SHA-256 hash.

### Build from source

For a separate five-person trial build, run `./scripts/package.ps1 -Pilot`. This build uses port 18092 and its own profile under `%LOCALAPPDATA%\Navo Pilot`. **Trial feedback** starts an optional local timer. See [Pilot protocol](docs/PILOT.md) for the measurement and export rules.

Install the Rust toolchain pinned in `rust-toolchain.toml`. Cargo fetches `lc-a2a`, `lc-chains` and `lc-memory` from a fixed LangChainRust revision on the first build. For real tasks, install and sign in to the CLI tools you plan to use.

To build a fresh checkout, run the following commands.

```powershell
git clone https://github.com/atliliw/navo.git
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
- Each folder shows five conversations initially. Use **Show more**, search, pin, archive, or restore to organize them. Each conversation appears once. **Recents** keeps conversations from folders outside the project list accessible. Opening a conversation restores its project.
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

Send follow-ups in the same composer, including while a response is running. The sidebar keeps one entry titled from the first request. **New task** starts a separate conversation. Selecting an earlier turn or replying from another window continues the latest turn. Existing replies to the same message are shown in send order without modifying the original files. The task board still tracks each run separately. The prompt includes up to six earlier exchanges, capped at 12,000 characters. Each turn starts a fresh CLI process. While a task runs, the UI polls for progress every 400 ms. Expand the timeline to inspect output and message handoffs. **Files** shows current disk contents and previews up to 256 KiB per file.

## Project memory and agent handoffs

Use **Hand off** on a completed reply to start a separate draft with the other engine. For example, let Claude Code investigate an intermittent failure, then ask Codex to write a regression test using that investigation. Review the selected agent, quoted text and verification settings before sending. Creating a draft does not run a CLI.

Use **Project memory** in the composer to find previous questions and answers in this project. Expand a result to inspect the excerpt, attach up to three different replies, and remove any unwanted references before sending. After submission, the reference count opens the saved excerpts and links back to the original conversations. Unsent drafts live in the current tab until a reload.

Search uses LangChainRust's `lc_memory::LexicalScorer` locally, with exact phrase matching and adjacent Han character pairs. No embedding service is required. A query ranks the latest 300 completed nonempty replies, including archived conversations. It checks the first 320 characters of each question and the first 24,000 characters of each reply, returning up to 12 results with one excerpt of up to 1,400 characters each. Direct handoff uses the first excerpt. Historical answers may be outdated.

The desktop API accepts `POST /api/memory/search` with `project` and `query`. Pass the selected `{id, part}` pairs in the `references` array of `POST /api/sessions`. The server checks the project and reads each original reply again. The selected excerpts become part of the prompt for that run and can appear in local run logs. Normal follow-up history is unchanged.

## Verified delivery

Choose **Delivery** or select a runner beside **Verify**. Verification applies to one submission. Follow-ups start with verification off so a question does not restart the implementation loop. The service resolves the runner from its PATH and runs it at the project root.

**Local tests only** runs the selected suite without starting a model or consuming a repair attempt. Run it before editing, then choose **Run tests again** in the same chat. **Delivery → Retest against originals** resumes the latest protected check for the selected project and runner. For a particular older baseline, reopen its chat. **New baseline** asks for confirmation and starts a separate chat. Navo keeps the first nonempty set of recognized test files for each runner in that conversation. If the current suite passes after an original file changes, Navo also runs the candidate code with the original tests in a temporary copy. The history totals include both local and agent checks, with separate counts for each. Project tests execute with local permissions and can modify files. Only run trusted projects.

On Windows, **Keep original tests** saves an encrypted copy for this account after confirmation. The default remains memory only. Manage up to eight retained copies under **Delivery → Saved originals**. The fingerprint must match the original project and runner. A failed check can be handed to another enabled engine as an editable draft in the same chat. The next run receives compact evidence from both sides of the failed replay, preserves the runner and baseline, and has peer review off until you enable it. Nothing runs until you send the draft.

The result card shows the passing test count, diagnostic hints when available and a link to the report. For a failed check, **Prepare fix** creates an editable draft with verification enabled. The next turn receives a bounded diagnostic summary in the normal conversation history, without copying the full runner log. Review the draft before sending. The desktop API accepts a local check with `"delivery":{"suite":"node","repairs":0,"check_only":true}` in a session request without references, review or workflow.

| Suite | Command |
| --- | --- |
| Cargo | `cargo test --workspace --color never` |
| Node.js | `node --test --test-reporter=tap` |
| Python | `python -m unittest discover -v` |

The Node.js and Python presets use their built-in test runners. Projects that require npm scripts or pytest need a compatible test entry point.

1. Navo snapshots dedicated test files before the lead starts. Every required run must exit successfully and report at least one passing test. Removed originals and fewer passing cases than the replay block acceptance. See [scope and limits](docs/ORIGINAL_TESTS.md#scope-and-limits).
2. With peer review enabled, the other agent examines the files and evidence. It must return `FINAL: APPROVE` or `FINAL: REVISE` with findings on subsequent lines. Approval triggers another check against the same originals.
3. Failed checks and revision requests go back to the lead. Choose zero to three extra repair attempts. The default is one. This budget replaces the normal workflow round limit. A launch error, timeout, or ambiguous verdict ends the run. Each test run is limited to the shorter of 300 seconds and the configured turn timeout.
4. **Copy summary** includes counts, outcomes, the runner and the original test fingerprint. The full JSON export can include prompts, local paths and logs. Long logs retain only their tail. A passing report covers the checks executed at that time. It cannot establish that the suite covers every requirement.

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

Use the pinned Rust toolchain and Node.js 22 or newer for development. The integration tests use mock agents, temporary workspaces, and real local test processes. They do not need model credentials. On Windows, stop the desktop server before rebuilding its executable.

```powershell
cargo fmt --package navo -- --check
cargo clippy --locked --all-targets --no-deps -- -D warnings
cargo test --locked
node --test tests/threads.test.cjs tests/checks.test.cjs
npm exec --yes --package=prettier@3.6.2 -- prettier --check "web/*.{js,css,html}" "tests/*.cjs"
```

For queue changes, run `cargo test --locked --test desktop concurrent_replies_form_one_persistent_chain -- --ignored --exact`. This submits 32 concurrent follow-ups to the same stale selection, waits for the mock agents, and verifies the saved chain after reload.

On Windows, run all checks with `powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -Stress -Repeat 3`. This runs formatting and lint checks once, then runs both test suites and the concurrency test three times. Omit `-Stress` for the regular suite and `-Repeat` for a single pass. The script uses the launcher's project-local target directory.

### Where to make changes

| Area | Entry points |
| --- | --- |
| Desktop requests and scheduling | `src/app.rs` handles HTTP requests, session persistence, cancellation, and the execution queue. |
| Conversation history | `src/app/history.rs` restores the send order and assembles bounded prompts. `web/threads.js` groups the same records for navigation. |
| File access | `src/projects.rs` tracks approved folders. `src/app/files.rs` handles listings, previews and transcripts. Removing a folder stops browsing its working tree, while chat history and saved transcripts remain accessible. |
| Agent execution | `src/agent.rs` starts the CLI. `src/runtime/stream.rs` processes output and usage. `src/runtime/process_tree.rs` handles cancellation on Windows. |
| Browser UI | `src/app/assets.rs` embeds the scripts in dependency order. `web/app.js` owns synchronization, `chat.js` renders exchanges, and `projects.js` owns navigation. |
| Testing | `tests/support/mod.rs` provides isolated test directories and mock agents. The sidebar tests use Node's built-in test runner. |
| Verification | `src/delivery/baseline.rs` captures and compares tests. `src/delivery.rs` runs the checks. `web/delivery.js` pairs the results and `web/checks.js` formats the summary. |

Write source, comments and interface keys in English. Keep Chinese translations in `web/locales/zh-CN.json`. Explain ordering, resource lifetimes and failure behavior next to the code that relies on them.

See the [feature plan](docs/FEATURE_PLAN.md) for product scope and the [implementation plan](docs/EXECUTION_PLAN.md) for module responsibilities, API routes, and test coverage.
