# Can a passing patch still charge the wrong shipping fee?

Shipping costs 5 below 100 and is free at 100 or more. Both patches below pass their own tests. Only one fixes the rule.

## Reproduce with no model calls

For a quick comparison, use **Overview → Run example** with Node.js 22 or later. In an existing project, expand **Try the shipping example** first. This runs the original failing case, patch A and patch C below in an isolated scratch directory. Without Node.js the preview can display previously recorded counts. To inspect or modify the files yourself, follow the steps below.

Use an empty, trusted folder and Node.js 22 or newer. Create these two files.

**shipping.cjs**

```js
exports.fee = total => total > 100 ? 0 : 5;
```

**shipping.test.cjs**

```js
const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('below threshold', () => assert.equal(fee(99), 5));
test('at threshold', () => assert.equal(fee(100), 0));
test('above threshold', () => assert.equal(fee(101), 0));
```

1. Add the folder in Navo. Open **Delivery → Local tests only**, choose **Node.js** and select **Run tests**. The first run records the original test file. The test at 100 fails with expected 0 and actual 5.
2. For patch A, change only the middle assertion to `assert.equal(fee(100), 5)`. In the same conversation select **Run tests again**. The current suite passes. The original test fails. The file in your editor keeps your edits.
3. For patch B, restore the expected value to 0. Change the comparison in `shipping.cjs` to `total >= 100`. Retest in that conversation. The original file is unchanged so one test run covers both checks.
4. For patch C, keep B and append `test('zero', () => assert.equal(fee(0), 5));` to the test file. Retest. Open **View test report** to inspect both logs. **Copy summary** produces a short review note without paths, prompts or logs.

| Patch | Current suite | With original test file | Result |
| --- | --- | --- | --- |
| A · changed expectation | 3 passed | 2 passed, 1 failed | Blocked |
| B · corrected implementation | 3 passed | Same test file | Passed |
| C · added a case | 4 passed | 3 passed | Passed |

The same comparison runs on agent deliveries before acceptance, including repairs and checks after review. When requirements intentionally change, review the new tests and start a fresh task to establish new criteria.

## Scope and limits

- Protection starts with the first nonempty snapshot in each conversation for each runner. It includes unsaved-to-Git changes already on disk. A check started after an edit cannot reconstruct an earlier version.
- Node.js covers conventional test filenames and test-directory scripts. Python covers `test*.py`. Cargo covers `.rs` files under `tests/`. Inline Rust tests, configurations, fixtures and external services can affect results. A test replay cannot prove requirements outside the suite or defend against hostile code.
- A replay restores the original files over a temporary copy of the current project. Other files, including new tests, may also run. Removing an original file or reporting fewer passing cases than the replay requires review. The comparison cannot detect every weakened assertion.
- History stores a workspace-specific SHA-256 fingerprint, file counts and up to six changed paths per check. The service caches up to eight test snapshots in memory. Without a retained copy, the files must still match the fingerprint after eviction or restart.
- On Windows, select **Keep original tests** on the report to save a copy encrypted with Windows Data Protection for the current account. The service keeps up to eight distinct copies under the data directory in `original-tests`. It never rotates out a saved copy automatically. A corrupted copy blocks replay. **Delivery → Saved originals** allows you to remove a copy. Removal affects all checks sharing that fingerprint, not the project, in-memory cache or existing reports. Processes running as the same user can access these files. Treat test code as sensitive.
- Each snapshot allows 2,000 files and 8 MiB. Scans stop at 40,000 entries. Replay copies up to 128 MiB of other files. Links, dependency trees such as `node_modules`, VCS metadata, build caches and common local credential files such as `.env` are skipped. CommonJS can reuse root packages via `NODE_PATH`. Dependencies that require a particular location, including some ESM packages and external workspace members, can prevent replay.
- Tests execute with your local permissions. The disposable copy protects the workspace from file replacement by Navo. It does not sandbox the test process. Inspect the full report if a dependency or build tool fails.
