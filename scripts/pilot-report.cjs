// Process only manually shared feedback files. Never open a project, an app
// profile or a test report. Multiple responses from one browser count once.
const fs = require('node:fs');
const path = require('node:path');
const { trialAnswers, trialIssues } = require('../web/pilot.js');

const returns = ['no_result', 'pending', 'not_returned', 'returned'];
function summarize(files) {
  const people = new Map();
  let invalid = 0;
  for (const item of files) {
    const valid =
      item?.format === 'navo-pilot-1' &&
      typeof item.participant === 'string' &&
      /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(item.participant) &&
      trialAnswers.includes(item.outcome) &&
      trialIssues.includes(item.issue) &&
      returns.includes(item.return_check) &&
      (item.first_seconds === null
        ? item.outcome === 'blocked' && item.return_check === 'no_result'
        : Number.isSafeInteger(item.first_seconds) &&
          item.first_seconds >= 0 &&
          item.return_check !== 'no_result');
    if (!valid) {
      invalid++;
      continue;
    }
    const id = item.participant.toLowerCase();
    const prior = people.get(id);
    // A follow-up must not rewrite the first attempt into an unassisted success.
    if (!prior) people.set(id, { ...item });
    else {
      if (returns.indexOf(item.return_check) > returns.indexOf(prior.return_check))
        prior.return_check = item.return_check;
      if (trialAnswers.indexOf(item.outcome) > trialAnswers.indexOf(prior.outcome))
        prior.outcome = item.outcome;
      if (prior.issue === 'none') prior.issue = item.issue;
    }
  }
  const rows = [...people.values()];
  const count = (pred) => rows.filter(pred).length;
  return {
    participants: rows.length,
    independent: count((r) => r.outcome === 'independent'),
    assisted: count((r) => r.outcome === 'assisted'),
    blocked: count((r) => r.outcome === 'blocked'),
    returned: count((r) => r.return_check === 'returned'),
    pending: count((r) => r.return_check === 'pending'),
    noResult: count((r) => r.return_check === 'no_result'),
    noReturn: count((r) => r.return_check === 'not_returned'),
    issues: Object.fromEntries(trialIssues.map((key) => [key, count((r) => r.issue === key)])),
    invalid,
  };
}

if (require.main === module) {
  const folder = process.argv[2];
  if (!folder) throw Error('Usage: node scripts/pilot-report.cjs <feedback folder>');
  const responses = fs
    .readdirSync(folder, { withFileTypes: true })
    .filter((f) => f.isFile() && /^navo-trial-.*\.json$/i.test(f.name))
    .map((f) => {
      try {
        const file = path.join(folder, f.name);
        if (fs.statSync(file).size > 4096) return null;
        return JSON.parse(fs.readFileSync(file, 'utf8'));
      } catch {
        return null;
      }
    });
  const result = summarize(responses);
  console.log(JSON.stringify(result, null, 2));
  if (result.participants !== 5)
    console.log('Need exactly five distinct trial IDs for this cohort.');
  else if (result.pending) console.log('Repeat checks are still pending.');
  else
    console.log(
      result.independent >= 4 && result.returned >= 2
        ? 'Pilot thresholds met. Confirm five distinct people and review the reported issues.'
        : 'Pilot thresholds not met. Inspect the blockers before widening the trial.',
    );
}
module.exports = { summarize };
