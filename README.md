# Navo

**Did the fix pass the original tests?** Navo checks the files that existed before an edit and shows the current and original results side by side when those tests change. Use it with Claude Code, Codex, Custom API agents or your editor. [Try the free-shipping example](docs/ORIGINAL_TESTS.md) with Node.js and no model credentials.

The first launch uses Simplified Chinese for Chinese browser locales and English otherwise. Use **ZH** or **EN** in the header to switch languages. The browser remembers this preference. Project names, chat history, agent output and file contents stay in their original language. Windows controls the language of native system menus. Keep interface text in English and add translations in `web/locales/zh-CN.json`.

Navo runs Claude Code, Codex and Custom API agents on a project. Assign a lead, request a peer review, or run a parallel team that splits a question across several agents, and follow the work in a local web interface. The optional delivery mode runs the project's tests before accepting a result. Custom API agents do not require Claude Code or Codex.

## Get started

### Windows x64 preview

If you have the preview ZIP, extract it and double-click `navo.exe`. It opens the loopback workbench on port 18090. The preview uses its own workspace, history and browser profile under `%LOCALAPPDATA%\Navo`. Reopen it by double-clicking again. Use the sidebar power button to stop it. This build does not require Rust.

In **Overview**, choose **Run example**. Navo runs a fixed Node.js example in a temporary folder through the local verification engine. Each patch passes its own tests. Only the second passes the original tests. Expand either report to see the runner output. With no Node.js installation, **View recorded results** displays a labeled previous run. This example does not sign in to models, run an agent, edit projects or create conversations.

To build the archive on Windows, use the pinned toolchain and run `./scripts/package.ps1` from PowerShell. It writes the archive to `dist/` and prints its SHA-256 hash.

### Build from source

For a separate five-person trial build, run `./scripts/package.ps1 -Pilot`. This build uses port 18092 and its own profile under `%LOCALAPPDATA%\Navo Pilot`. **Trial feedback** starts an optional local timer. See [Pilot protocol](docs/PILOT.md) for the measurement and export rules.

Install the Rust toolchain pinned in `rust-toolchain.toml`. Cargo fetches `lc-a2a`, `lc-chains` and `lc-memory` from a fixed LangChainRust revision on the first build. Claude Code and Codex roles require the matching CLI installed and signed in. Custom API roles do not require a CLI.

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
- Folder selection, pins, archives, and collapsed sections are browser preferences. Unsent drafts are separate for each project or conversation and persist in the current browser profile when local saving is on. See [Local drafts](#local-drafts).

### Local drafts

Navo saves unsent composer drafts in IndexedDB in this browser profile by default, so they survive refresh, tab close and local service restart. Use **Save drafts on this device**, **Clear local drafts** (removes all saved browser drafts), and **Saved drafts** in the composer's draft panel. A draft keeps the exact message text, cursor selection and scroll position, plus the selected mode, team, runner, repair and budget options; restoring never sends or reads project files. If multiple versions exist or the editor already contains different text, choose which version to restore. Saved team and tool choices are revalidated; missing agents, tools or references are flagged, and references must be selected again. Approved files, handoff snapshots, reference bodies, connection keys and execution authorization are not stored. A failed or unconfirmed send keeps the draft; a confirmed send removes only the submitted version and keeps text typed while waiting.

Local saving is tied to this browser profile, the workbench origin (scheme, host and port) and the local Navo data directory. Turning it off keeps new drafts in memory only. Private or restricted windows, another browser profile or port, clearing site data, changing the data directory, or exiting before a pending write completes can prevent or lose saved drafts. Saved drafts can include sensitive message text; protect access to the browser profile.

## Manage agents and workflows

1. Open **Agents** and choose **+ Register agent** to register a role. Choose **Custom API**, **Claude Code**, or **Codex**, and enter a name and instructions. For CLI roles, leave the model ID empty to use the CLI default. For Custom API roles, see [Custom API agents](#custom-api-agents). Enabling a role makes it available for assignment. Execution depends on the matching CLI or connection, authentication, and model access.
2. Open **Workflows** to save a lead, an optional reviewer, a round limit, and shared instructions. Each agent receives its own role instructions. Both receive the shared instructions. CLI lead and reviewer pairs must use different engines; distinct Custom API profiles can pair, including on the same connection. A profile cannot review itself. Saving a workflow does not start it.
3. Choose **Use workflow** or select a custom team in **New task**. A template fills in the prompt without submitting it. Press **Enter** to send, **Shift+Enter** for a new line, or **Ctrl+K** for a new task.
4. Open **Task board** to filter by agent and inspect the configuration snapshot, messages, output, and timing. Disabling a profile affects future submissions. Follow-ups use the current configuration.
5. Open **Activity** to see completed turns and reported input and output tokens. A dash means no usage was reported. The display does not estimate cost or add separate cache counters.

Each task binds to a folder at submission. One desktop instance runs tasks sequentially. Other instances and the A2A server use separate queues. Stopping a task leaves existing file changes in place.

Send follow-ups in the same composer, including while a response is running. The sidebar keeps one entry titled from the first request. **New task** starts a separate conversation. Selecting an earlier turn or replying from another window continues the latest turn. Existing replies to the same message are shown in send order without modifying the original files. The task board still tracks each run separately. The prompt includes up to six earlier exchanges, capped at 12,000 characters. Each CLI turn starts a fresh process; each Custom API turn sends one HTTP request. While a task runs, the UI polls for progress every 400 ms. Expand the timeline to inspect output and message handoffs. **Files** shows current disk contents and previews up to 256 KiB per file.

### Parallel team

Choose **New task → Parallel team**, select a lead and 2–8 distinct workers, then send a question. Use this mode for read-only analysis of the context you supply.

The lead assigns one subtask to each worker. An invalid plan stops the run before workers start. Each worker receives the task and supplied context, works concurrently with the others and returns its findings to the lead. The lead combines the findings into one reply. A successful run normally uses one call per worker plus two calls for planning and synthesis.

Follow the overlapping timelines in chat or open **Activity → Execution trace** to inspect the assignments and results.

### Parallel coding

In a trusted Git project with a commit, choose **New task → Parallel coding**. Select a lead and 2–8 workers, check the verification suite and describe the behavior you want. Each custom API profile needs file editing enabled. You can leave file selection and task assignment to the team.

Review the selected providers before sending. Project access shares a sample of filtered paths, short excerpts from root manifests and the README, search results, requested line ranges and selected source files from an isolated Git snapshot. Keep secrets out of project files and only use providers you trust with the code. Commit local changes first if the team needs to see them.

The lead and each worker can search eligible tracked paths and code beyond the initial sample, page through matches, open line ranges and repeat as they learn more. Follow searches and reads in the run trace. Project exploration has no fixed round count, file count or combined working-set size.

Set a shared budget for elapsed time, agent calls or reported tokens before starting. Blank fields leave those limits unset. Exploration, planning, editing and integration all draw on the same budget. Reserve enough calls for the team to finish. Token usage depends on provider reporting and a call already in progress can exceed the remaining allowance.

Navo keeps recent observations in a rolling window and excerpts large selections to fit prompts. Agents can request more ranges as needed. Individual file checks, message size limits and stalled-loop detection still apply. Manual file selection for a standalone API agent retains its separate limits.

For project planning, worker patches, conflict resolution and integration review sent through Anthropic Messages, Navo requests up to 16,384 output tokens per response, capped by the remaining reported token allowance when set. Exploration requests keep their 4,096-token output setting. The provider must support the requested response size.

The lead inspects the project and assigns one subtask per worker, including any shared module interfaces. Workers independently select files, propose edits and create new source or test files in separate detached Git worktrees. Navo merges their changes in selection order. If a three-way merge conflicts, the lead receives the base and both versions and proposes a resolution. The lead then checks the merged code for integration errors and can correct the changed files before verification. Large changes are excerpted for review. Follow each worker, merge and conflict in the run trace.

**Resume an interrupted model request.** During project-scope parallel coding, Navo retries transient API errors up to twice. Each attempt may incur charges and counts against the shared budget. If the request still fails, open the active chat within 90 seconds or the remaining task time, whichever is shorter. Retry with the original agent or select an authorized team member with edit access. Navo sends the failed request to the selected profile and keeps completed work in the running session. While the service is running, the choice applies to the pending request. A recovered request can also retry transient errors up to twice. Authentication and validation errors stop immediately.

**After a restart.** If the service stops while a project API request is waiting for a recovery choice, reopen the interrupted chat. Choose the original agent or an approved teammate to start a linked continuation. The selected agent takes over the remaining requests for that role. Navo checks the Git commit, agent configuration and connection revisions before continuing. Startup alone sends no model requests.

Navo temporarily stores the task, selected profiles, budget, pending requests and a bounded cache of model outputs under `recoveries` in the local data directory. These files may contain project content. A continuation reuses cached responses while reconstructing the candidate. Uncached work may require new calls. Keep the original commit and configuration available until recovery finishes.

**Token limits during recovery.** Every attempt consumes a call. If a project API attempt fails with a transient network error before reporting usage, Navo marks the amount unknown and permits retries within the remaining call, time and reported-token limits. Actual provider charges may include unreported usage. With a token limit set, missing usage from a successful reply, an interruption or an older record with no retry marker still blocks further calls.

**Repair a failed check.** For automatic project selection, choose a repair limit from 0 to 3 before sending. The default is 0. When a check fails, Navo uses the diagnostic and the merged patch history to identify the worker responsible for the affected files. The lead handles ambiguous ownership and failures across modules. A repair edits the current candidate and keeps the other changes. Navo reruns verification against the original baseline. The trace shows each repair attempt and its outcome. Invalid edits, an exhausted budget or a failed final check leave the candidate for review.

Review the combined diff, including new files, and test results in **Review changes** before choosing **Apply patch**. Invalid edits, unresolved conflicts, failed verification, a moved base commit, conflicting local changes or an incomplete diff block Apply. Verification runs project code locally, so only use repositories and test commands you trust.

### Reviewed plans (optional)

In **New task → Parallel coding**, turn on **Review plan first** (off by default). **Generate plan** runs only the lead's exploration and planning on a disposable snapshot of the project commit, using the shared budget; workers and their worktrees start only after approval. The **Work plan** card shows each member's task and optional acceptance criteria. Edit **Task** and **Acceptance criteria** only (team membership and order stay fixed), then choose **Save changes** to create a revision, **Reset changes**, **Cancel plan**, or **Start execution**. Tasks cannot be blank, unsaved edits block approval, and a conflict from another window requires **Reload latest plan**.

**Start execution** approves the saved revision once; repeated clicks or tabs reuse that execution. The project lock is acquired at approval, so other tasks can run while a plan waits; if the project is busy, the plan remains awaiting review. Approval rechecks the pinned commit, team and permissions, connection revisions, test baseline and budget; changed prerequisites, an expired deadline or an exhausted budget require a new plan. Planning calls and reported tokens stay counted, and a time limit continues running while the plan waits. The card shows calls used, reported tokens, remaining budget and time left; missing provider usage is shown as unknown, and with a token limit, unverified usage blocks approval. Limits count reported tokens only, and a call in progress can exceed the remaining allowance.

Awaiting-review plans are saved under `plans/` in the local data directory and return after refresh, tab close or a local service restart without calling a model. You can continue editing or approve them if the project commit, team, permissions, connections and baseline still match. If planning was interrupted by a restart, the plan is invalidated; start a new request unless you are resuming a paused API request through recovery. If approval dispatch was in progress when the service stopped, Navo marks the dispatch unknown and does not resubmit it. Approval never applies files: review the isolated candidate's full diff and test results in **Review changes**, then confirm **Apply patch**.

### Scoped verification and regression proof (0.6.0)

Scoped verification is opt-in in **New task → Parallel coding** with **Review plan first** on. Choose **Verification mode**: **Targeted tests** (Node.js or Cargo), **Bug-fix regression proof** (Node.js only), or the default **Standard check (full suite)**. Existing sessions keep their previous behavior. The lead proposes the scope, targets, reason and optional regression case; the **Work plan** card shows them under **Verification plan** with the exact commands and estimated run count. Nothing runs until you approve the saved revision.

- **Targeted tests** run only the approved targets, plus protected-test checks. Node.js targets are exact relative test files in the trusted project (up to 64; `.js`, `.mjs`, `.cjs`, `.ts`, `.mts` and `.cts` test files). Paths must be normalized; links, wildcards, absolute paths, traversal and option-like names are rejected. Cargo supports exactly one `package:test` target naming a registered workspace package and one integration test target, and runs `cargo test --locked -p <package> --test <test> --color never`; it never widens to `--workspace`. Cargo may still compile dependencies for that target.
- **Bug-fix regression proof** adds one named top-level Node.js test in an existing unmodified test file or a newly created file. The same test bytes and runner run against the candidate worktree's Git HEAD (the pinned base commit) and its uncommitted candidate changes. A non-test source change is required. Results are **Reproduced and fixed** (assertion failed before, passed after), **Not reproduced** (passed on both), **Still failing** (assertion failed on both), **Regressed** (passed before, failed after), or **Inconclusive** (skips or todo tests, duplicate or ambiguous names, runtime or non-assertion failures, missing dependencies, compile or syntax errors, timeouts, missing structured events, or inputs that changed during the run). The test's expected behavior describes what the test checks; it is not proof that every requirement is met.
- **Protected original tests** are checked separately from the scoped targets. Navo compares the candidate with the original test snapshot, blocks changes or deletions of original test files outside approved targets, and replays the approved targets with the original test bytes when an in-scope original changed; removed originals or fewer passing cases block. Protected tests must also pass for the candidate to be accepted.
- In the plan, edit **Test targets** (one per line) and, for regression plans, **Member**, **Test name**, **Test file**, **Create a new test file** and **Expected behavior**; **Save changes** creates a new revision. Unsupported mode and suite combinations are normalized or rejected before sending, and a scoped plan cannot be widened to the full suite. Missing, invalid or ambiguous targets stop the run and never fall back to the full suite.
- Preflight shows the limiting free space under **Available disk space** (or **Unknown (checked again before starting)**) and the drive used for temporary files. Each scoped run gets its own temporary directory under the system temporary directory; Cargo targeted builds use it as `CARGO_TARGET_DIR` with incremental compilation disabled. Free space is checked before starting and while tests run, and the run stops with a reason when space is low. Owned temporary directories and the temporary base worktree are removed after success, failure or cancellation; cleanup failures report the path and measured size. Shared caches, project target directories and other candidates are not touched. Navo does not install dependencies; the regression base view overlays only the test file on the base commit, so tests that need external packages may be inconclusive.
- Targets, regression inputs and runner arguments are validated again before every process; no shell or arbitrary flags are used. Timeouts and cancellation stop the test process (and its process tree on Windows). Verification runs project code with local permissions and is not an OS sandbox; use trusted projects only. Local uncommitted changes in your project are not copied into the isolated candidate, and uncommitted test edits require **Reset baseline to current test files** or stopping. Node.js 22 or newer is needed for the regression runner and demo.

**Review and recheck.** **Verification evidence** appears in the delivery card and **Review changes**, showing **Original code**, **Candidate**, **Protected original tests**, test source, commands, elapsed time and test digest. Missing, stale or mismatched evidence, a non-passing regression outcome or failed protected tests blocks **Apply patch**; changing the candidate, plan revision or base commit invalidates old evidence. **Draft follow-up test** creates an editable draft without sending it when the result is **Not reproduced**. **Recheck candidate** reruns only the approved targets on the same candidate through `POST /api/sessions/{id}/recheck` with `revision`, `fingerprint` and `idempotency_key`. It makes no model calls, does not widen the targets, returns updated changes and reuses the stored result for a repeated key. It answers 409 for a stale revision, wrong fingerprint, moved project HEAD, changed plan, expired, cancelled or invalidated plan, interrupted workspace operation or changed candidate worktree. Restart does not rerun verification automatically.

**Demo.** In **Try the shipping example**, **Run regression demo** runs two candidates through the same comparison engine in a disposable Git repository with no model calls or session history: the candidate that only tests 101 is **Not reproduced**, and the candidate that fixes and tests 100 is **Reproduced and fixed**. If Node.js is missing or you choose **View recorded demo**, results are labeled as recorded and no tests ran on this device; **Run live check** runs the demo when Node.js is available.

### Verify local changes (0.7.0)

Use **Verify local changes** on the delivery page, or the test button beside a project folder, to check changes you already made with Claude Code, Codex or your editor before committing. No agent, model connection, session or key is needed, and the run makes no model calls. The preview compares the final contents on disk with the current `HEAD`, covering staged and unstaged changes together. It is not the same as committing only the staged area: files that were staged and then edited again are flagged as partially staged, and changes that exist only in the staged area are reported as not verifiable in this mode. The preview lists changed, new and untracked files, suggested test targets, estimated temporary size and free disk space, and blocks with a reason when the project has no commit, unresolved merge conflicts, links, submodules, sensitive files or exceeds the snapshot limits (20,000 files or 256 MiB).

Nothing runs until you confirm the exact scope. Node.js checks compare one named test case in an existing test file that is unchanged from `HEAD`, or in a new test file, on `HEAD` and on the current snapshot; the same test bytes and runner are used on both sides. If there is no suitable test, you can instead describe one synchronous CommonJS (`.cjs`) export with a JSON array of arguments and a JSON expected value, and Navo runs a fixed temporary assertion without writing a test into your project. Optional protective targets are exact Node test files that must be unchanged from `HEAD` and must still pass; without any protective target, a passing sample only reports **Sample changed from failing to passing**, never a full fix. Cargo checks run one `package:test` target on the current snapshot only and report **Target passed** or **Target failed**, with no before/after comparison. Results are **Reproduced and fixed**, **Sample changed from failing to passing**, **Not reproduced**, **Still failing**, **Regressed**, **Inconclusive** or **Protected tests failed**; skipped tests, missing dependencies, export or runtime errors, ambiguous test names, changed original tests and timeouts are never treated as a fix.

Verification runs only on an independent Git copy in the system temporary directory, with the tested commit and the overlaid disk changes, and the copy is removed after success, failure, cancellation or timeout (300 seconds); cleanup failures are shown separately. Your project files, index, branches and untracked files are not modified and nothing is committed. Temporary copies are not a security sandbox: tests run with your local account permissions, dependencies are not installed, Node.js 22 or newer is expected, and you should only run trusted projects. Known gaps are always shown: the full test suite is not run, unselected tests are not checked, and staged-only changes are not verified separately.

Results are saved as minimal per-project history under `local-checks/` in the local data directory, keeping only the commit, snapshot fingerprint, selected targets, runner, outcome and timing; source code, logs, sample inputs and values, and absolute paths are not stored. **Verify again** re-reads the project, asks you to confirm the selection again and starts a new run; repeated clicks with the same request start only one run. Each result rechecks freshness with the current snapshot: after further edits it is marked as a historical result and its Markdown summary, which contains no source, logs, sample values or absolute paths, cannot be copied as current until you verify again. Refresh or restart does not rerun checks; unfinished runs become **Interrupted**. **Clear history** removes saved reports for the project and never touches project files.

The desktop API exposes `POST /api/local-checks/preview`, `POST /api/local-checks`, `GET /api/local-checks?project=...`, `GET /api/local-checks/{id}`, `POST /api/local-checks/{id}/cancel`, `POST /api/local-checks/{id}/freshness` and `DELETE /api/local-checks/{id}` on the loopback workbench.

### Custom API agents

Register Custom API agents under **Agents → + Register agent** with **Agent type: Custom API**. Choose an existing connection or **New connection…**, enter a **Model ID** and instructions, and save. Custom API roles do not require Claude Code or Codex. One connection can serve several agents, models and roles with independent instructions and permissions. Custom API profiles can lead, review, take handoffs and mix with CLI roles. When lead and reviewer share a connection and model, Navo notes that it is not an independent model check. With peer review enabled, choose an explicit reviewer for a Custom API lead.

To configure a connection, open **Connections → New connection** (or create it inline in the agent editor). Enter a **Connection name**, choose a **Protocol**, enter a **Base URL**, choose **Authentication**, and enter the **API key**. The three protocols are:

| Protocol | Default request URL | Default authentication |
| --- | --- | --- |
| OpenAI Chat Completions | `<base>/v1/chat/completions` | Bearer token |
| OpenAI Responses | `<base>/v1/responses` | Bearer token |
| Anthropic Messages | `<base>/v1/messages` | x-api-key |

Choose the protocol explicitly; the model name does not choose one. Model IDs are typed by hand. The form shows the **Final request URL**: path prefixes are preserved, and `/v1` plus the protocol path are appended to a base URL unless it already ends in `/v1` or is a matching full endpoint. HTTPS is required except for loopback addresses, which may use HTTP; **No authentication (loopback only)** is available only for loopback endpoints. Enter a **Test model ID** when testing from **Connections**; **Test connection** asks for confirmation and sends one fixed short message without reading project files; your provider may charge for it. For authenticated connections, changing the protocol or request address requires entering the API key again, and the old key is not sent to the new destination.

API keys are stored encrypted on this device, never shown again, and not written to chats. The composer shows the destination and access level before you send. Navo does not estimate costs or follow redirects. See Parallel coding for the automatic retry policy. The usage panel counts each attempt, including retries. It distinguishes failed requests, interruptions, replies without token counts and older records with no known reason. Totals include only reported usage. An explicit zero counts as a report. If an attempt has unknown usage, the exact remaining token allowance is unknown. Before requests that include conversation context, peer review or a handoff, Navo asks you to confirm each Custom API destination.

New Custom API agents are **Read-only**. They can chat and perform read-only diagnosis with text only and receive no tools, terminal or file access. Enable **Generate candidate edits** to allow verified edits (**Can edit approved files**). For a verified task, select files under **Files the API agent may edit** (keep secrets and protected test files unchecked) and choose **Preview payload** to inspect the exact text and hashes; only checked files are sent. Hashes are pinned when the task is submitted, and changing the selection requires a new preview. The agent returns a structured replacement patch; Navo validates it against the approved files and writes a candidate patch in an isolated worktree. Project files stay unchanged until you review and apply the patch; **Undo** restores the patch only if affected files have not changed. Repair handoffs to an editable Custom API agent use **Approved repair files**; test files cannot be approved.

Limits: only existing UTF-8 text files (at most 32 files, 1 MiB each, 2 MiB total); exact substring replacements only; no file creation, rename, delete or move; credential files, Git metadata, generated dependency directories, Navo artifacts, links and paths outside the project are rejected; no shell commands, tool calls or remote sessions; a connection test checks one short reply, not coding quality. Verification still runs project code locally with local permissions.

## Project memory and agent handoffs

Use **Hand off** on a completed reply to start a separate draft with another agent. For example, let Claude Code investigate an intermittent failure, then ask Codex or a Custom API agent to write a regression test using that investigation. Review the selected agent, quoted text and verification settings before sending. Creating a draft does not start a model call.

Use **Project memory** in the composer to find previous questions and answers in this project. Expand a result to inspect the excerpt, attach up to three different replies, and remove any unwanted references before sending. After submission, the reference count opens the saved excerpts and links back to the original conversations. Unsent drafts use the same local browser storage as other composer drafts; see [Local drafts](#local-drafts).

Search uses LangChainRust's `lc_memory::LexicalScorer` locally, with exact phrase matching and adjacent Han character pairs. No embedding service is required. A query ranks the latest 300 completed nonempty replies, including archived conversations. It checks the first 320 characters of each question and the first 24,000 characters of each reply, returning up to 12 results with one excerpt of up to 1,400 characters each. Direct handoff uses the first excerpt. Historical answers may be outdated.

The desktop API accepts `POST /api/memory/search` with `project` and `query`. Pass the selected `{id, part}` pairs in the `references` array of `POST /api/sessions`. The server checks the project and reads each original reply again. The selected excerpts become part of the prompt for that run and can appear in local run logs. Normal follow-up history is unchanged.

## Verified delivery

Choose **Delivery** or select a runner beside **Verify**. Verification applies to one submission. Follow-ups start with verification off so a question does not restart the implementation loop. The service resolves the runner from its PATH and runs it at the project root.

**Local tests only** runs the selected suite without starting a model or consuming a repair attempt. Run it before editing, then choose **Run tests again** in the same chat. **Delivery → Retest against originals** resumes the latest protected check for the selected project and runner. For a particular older baseline, reopen its chat. **New baseline** asks for confirmation and starts a separate chat. Navo keeps the first nonempty set of recognized test files for each runner in that conversation. If the current suite passes after an original file changes, Navo also runs the candidate code with the original tests in a temporary copy. The history totals include both local and agent checks, with separate counts for each. Project tests execute with local permissions and can modify files. Only run trusted projects.

On Windows, **Keep original tests** saves an encrypted copy for this account after confirmation. The default remains memory only. Manage up to eight retained copies under **Delivery → Saved originals**. The fingerprint must match the original project and runner. A failed check can be handed to another enabled agent as an editable draft in the same chat. The next run receives compact evidence from both sides of the failed replay, preserves the runner and baseline, and has peer review off until you enable it. Nothing runs until you send the draft.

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

For a scoped plan, pass `"review_plan": true` together with `"project_scope": true`, `"isolate": true` and a non-check `"delivery"` in the same request, and set `"verification_mode"` to `"targeted"` or `"regression"`; omitting it keeps legacy full-suite behavior. The lead returns a `verification` object (`scope`: `"targeted"` or `"suite"`, `targets`, optional `regression` with `case_id`, `worker_id`, `expected`, `path`, `name` and `new_file`, and `reason`). `GET /api/sessions/{id}/plan` and `PATCH /api/sessions/{id}/plan` carry the optional `verification` spec, and every edit creates a new revision. `GET /api/sessions/{id}/changes` includes the read-only `verification` report (`spec`, `outcome`, `before`, `after`, `detail`, `elapsed_ms`, `test_digest`, `protected_passed`).

Ordinary full-suite session requests, including **Standard check (full suite)**, local checks (`"check_only": true`) and legacy reviewed plans, now require top-level `"full_suite_confirmed": true` on `POST /api/sessions`; without it the request is rejected before any model or test process starts. Targeted and regression requests do not require the flag and can never be widened to the full suite by it, by a later plan edit, approval, recovery or recheck.

## CLI agents and collaboration protocol

For CLI runs, Claude Code leads by default. Use `--lead codex` to switch roles or `--no-peer-review` to run only the lead. Use `--max-rounds` and `--turn-timeout-secs` to bound execution. A round includes up to two CLI invocations.

Both CLI agents work in the same folder. The hub passes prompts through stdin. Agents can use `navo say --run-dir <run> --from claude --to codex --text "Review the changes"`. The recipient gets new messages in its next prompt. An agent can signal `WAIT` or return `FINAL: <answer>`. In review mode, the hub relays an unsubmitted candidate to the reviewer and sends feedback back to the lead. A timeout stops the process. Nonzero exits include the tail of stderr.

Default programs are `claude.cmd` and `codex.cmd` on Windows, and `claude` and `codex` elsewhere.

```text
claude -p --output-format stream-json --verbose --include-partial-messages --permission-mode acceptEdits --allowedTools Bash(*) Read Write Edit Glob Grep --add-dir <workspace>
codex exec --json --skip-git-repo-check --sandbox workspace-write --color never -C <workspace> --output-last-message <file>
```

Override programs with `--claude-bin` or `--codex-bin`. Repeat `--claude-arg` or `--codex-arg` to replace the corresponding argument list.

For solo Codex chat, opt in to the local Codex app-server stdio runner with `--codex-app-server` or `NAVO_CODEX_APP_SERVER=1`. It starts `codex app-server` with `approvalPolicy: "never"` and `sandbox: "workspace-write"`, binds the running turn to its `threadId` and `turnId`, and sends `POST /api/sessions/{id}/steer` messages through `turn/steer` with the expected turn id. The session records `accepted` before waiting for the runner's `delivered`, `rejected` or `unknown` confirmation. Active runs that do not support steering reject follow-ups instead of queueing a second run; completed chat follow-ups still start a new turn. Peer review, verification and parallel tasks keep the existing runners and timeout/cancellation behavior.

## Optional A2A service

Start the A2A 1.0.1 JSON-RPC service and submit a task from another terminal.

```powershell
cargo run -- a2a --workspace "D:\path\to\project" --port 8080
cargo run -- task --endpoint http://127.0.0.1:8080 "Fix the failing test and explain the changes"
```

The agent card is at `/.well-known/agent-card.json`. Configure a bearer token with `--auth-token` or `AGENT_HUB_TOKEN`. A non-loopback bind requires a token. The desktop UI binds only to 127.0.0.1.

## Storage and trust

The default data directory is `%USERPROFILE%\.agent-hub-desktop`. Override it with `--data-dir`. The service stores projects in `projects.json`, profiles and workflows in `registry.json`, Custom API connection metadata in `connections.json`, session snapshots in `sessions/<id>.json`, and reviewed plans as versioned JSON files in `plans/<session-id>.json`. Typical plan files contain the task, assignments, team profile snapshots, reference excerpts and budget details. The stable local instance ID is stored in `instance_id`. On Windows, API keys are stored separately under `connection-secrets/`, encrypted for the current Windows user with DPAPI; other platforms cannot save connection keys. Each project stores transcripts, mailbox files, and final results under `.agent-hub/runs/<run-id>/`.

Use trusted projects only. Claude Code and Codex agents can run shell commands and modify files; Custom API agents receive only text and explicitly approved file contents and never receive terminal or arbitrary file access. Verification executes project code on your machine. Settings, logs and reviewed-plan files are plain text, and repair, review or plan prompts may include log or reference excerpts. Browser drafts are stored locally in the browser profile. Keep credentials out of prompts, role instructions, messages, and test output.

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
| Agent execution | `src/agent.rs` starts the CLI. `src/runtime/api.rs` dispatches Custom API agents to `src/providers.rs`. `src/runtime/stream.rs` processes output and usage. `src/runtime/process_tree.rs` handles cancellation on Windows. |
| Custom API agents | `src/connections.rs` stores endpoints and encrypted keys, `src/providers.rs` adapts the three protocols, and `src/delivery/api_patch.rs` validates approved-file patches. `web/connections.js`, `web/connection-ui.js`, `web/api-agent.js` and `web/api-files.js` provide the UI. |
| Browser UI | `src/app/assets.rs` embeds the scripts in dependency order. `web/app.js` owns synchronization, `chat.js` renders exchanges, and `projects.js` owns navigation. |
| Testing | `tests/support/mod.rs` provides isolated test directories and mock agents. The sidebar tests use Node's built-in test runner. |
| Verification | `src/delivery/baseline.rs` captures and compares tests. `src/delivery.rs` runs the checks. `web/delivery.js` pairs the results and `web/checks.js` formats the summary. |

Write source, comments and interface keys in English. Keep Chinese translations in `web/locales/zh-CN.json`. Explain ordering, resource lifetimes and failure behavior next to the code that relies on them.

See the [feature plan](docs/FEATURE_PLAN.md) for product scope and the [implementation plan](docs/EXECUTION_PLAN.md) for module responsibilities, API routes, and test coverage.
