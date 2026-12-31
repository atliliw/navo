// The summary can be pasted into a review. Use an allowlist of structured
// fields so prompts, paths, runner output and model responses stay local.
function verificationSummary(run, translate) {
  const t = translate;
  const suite = { node: 'Node.js', python: 'Python', cargo: 'Cargo' }[run.delivery.suite];
  const baseline = run.events.find((e) => e.type === 'test_baseline');
  const verificationMode = run.delivery.verification_mode || run.verification_mode || '';
  let verdict;
  if (run.status !== 'completed') verdict = 'Not verified';
  else if (verificationMode === 'targeted' || verificationMode === 'regression') {
    // Scoped verification is never summarized as the generic "Verified".
    const changes = run.changes || run.last_changes || null;
    const verification =
      typeof globalThis !== 'undefined' ? globalThis.Verification : null;
    const model =
      verification && typeof verification.verificationModel === 'function'
        ? verification.verificationModel(changes, run)
        : null;
    verdict = model && model.titleKey ? model.titleKey : 'Verification requires review';
  } else if (run.delivery.check_only || !baseline?.files) verdict = 'Current tests passed';
  else verdict = 'Verified';
  const lines = ['Navo · ' + suite + ' · ' + t(verdict)];
  const count = (n) => (Number.isSafeInteger(n) && n >= 0 ? n : 0);
  for (const { type, attempt, report, phase } of run.events) {
    if (type !== 'delivery' || !report) continue;
    const title = t(report.original?.replay ? 'Original tests' : 'Current tests');
    const row = ['#' + count(attempt) + ' ' + title];
    if (phase === 'blocked') row.push(t('Check incomplete'));
    else {
      row.push(t('{n} passed').replace('{n}', count(report.tests)));
      for (const key of ['failed', 'skipped']) {
        const value = count(report.diagnostic?.[key]);
        if (value) row.push(t('{n} ' + key).replace('{n}', value));
      }
      if (!report.passed && !report.diagnostic?.failed) row.push(t('Not verified'));
    }
    lines.push('- ' + row.join(' · '));
  }
  if (baseline?.files && /^[a-f0-9]{64}$/.test(baseline.digest)) {
    lines.push(t('Original tests') + ' · SHA-256 ' + baseline.digest);
  } else lines.push(t('No original test fingerprint available.'));
  if (run.isolate === true) lines.push(t('Isolated Git worktree'));
  else if (run.isolate === false && !run.delivery.check_only)
    lines.push(t('Direct project folder'));
  if (run.budget && typeof run.budget === 'object') {
    const numbers = (value) =>
      Number.isFinite(Number(value)) && Number(value) >= 0 ? Number(value) : 0;
    const calls = numbers(run.budget.calls);
    const tokens = numbers(run.budget.reported_tokens);
    const seconds = (numbers(run.budget.elapsed_ms) / 1000).toFixed(1);
    lines.push(
      t('Execution limits') +
        ' · ' +
        calls +
        ' ' +
        t('agent call(s)') +
        ' · ' +
        tokens +
        ' ' +
        t('reported token(s)') +
        ' · ' +
        seconds +
        ' s',
    );
    if (run.budget.missing_usage)
      lines.push(
        t('Some agent calls did not report usage; remaining token budget cannot be confirmed.'),
      );
    if (run.budget.stop_reason) {
      const transportOnly =
        run.budget.stop_reason === 'missing_usage' &&
        typeof budgetTransportOnlyMissing === 'function' &&
        budgetTransportOnlyMissing(run.budget);
      if (!transportOnly)
        lines.push(t('Stop reason') + ' · ' + String(run.budget.stop_reason));
    }
  }
  if (run.delivery.suite === 'cargo')
    lines.push(
      t(
        'Only Rust integration tests in tests/ are protected. Inline tests run with the current code.',
      ),
    );
  return lines.join('\n');
}

// Only reuse a check with actual originals. A blocked retry may have no
// snapshot of its own, so keep looking back through project history.
function recentBaseline(rows, workspace, suite) {
  return rows.find(
    (row) =>
      row.workspace === workspace &&
      row.delivery?.suite === suite &&
      row.last_check?.original?.files > 0 &&
      !['queued', 'running'].includes(row.status),
  );
}

// History contains both model-free checks and agent tasks. Count final
// outcomes from the same rows the user sees, including failed local runs.
function deliveryStats(runs) {
  return [
    ['Local checks', runs.filter((r) => r.delivery.check_only).length],
    ['Agent checks', runs.filter((r) => !r.delivery.check_only).length],
    ['Passed', runs.filter((r) => r.status === 'completed').length],
    ['Not verified', runs.filter((r) => r.status === 'failed').length],
  ];
}
if (typeof module !== 'undefined')
  module.exports = { verificationSummary, recentBaseline, deliveryStats };
