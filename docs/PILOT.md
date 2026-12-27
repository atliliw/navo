# Five-person pilot

## What we want to learn

Recruit five developers who have never used Navo. Each needs Windows x64 and a trusted project with tests that already work under Node.js built-in tests, Python unittest or Cargo. This deliberately narrow cohort cannot establish broad adoption. Record launch failures separately, including any person who cannot open the unsigned executable.

Use the archive built with `./scripts/package.ps1 -Pilot`. Keep this separate from the regular preview. Participants should open **Trial feedback** and start the timer. Ask each person to get a result on their own project without invoking a model. Let them try before offering help. A failed assertion is a real result. Missing tools, blocked checks, empty suites and the shipping example do not qualify. If someone stops, ask them to choose **I could not finish**.

After the first attempt, ask each participant to review and save the feedback file. Ask for an updated export after seven full days from their first result. Do not ask for extra tests during the observation period. Do not collect project archives or full verification logs.

## What the numbers mean

- **First result** measures seconds from opting in until the first completed local check with a passing case or a reported failure. It excludes download and setup time. A first-run survey records whether help was needed. Only the participant can confirm it was a real project.
- **Repeat check** requires another qualifying local check started at least 24 hours later and finished within 168 hours of the first result. Same-day retries, repeated exports and opening the app do not qualify. An outstanding follow-up is unknown, not evidence of abandonment. The repeat signal alone does not establish motivation.
- **Targets** are four independent completions and two repeat checks among five distinct people. They are a working decision rule for this pilot. Verify the people separately from the random browser IDs and review the reported friction even if both targets are met.

## Privacy and review

The browser stores a random ID, start time and two answers only after an explicit start. The feedback panel derives elapsed time and repeat status on demand from existing session summaries. The participant sees the export before saving and shares the JSON file separately. No feedback endpoint or background upload is used. Clearing the trial removes the ID, time and answers from that browser. It leaves downloaded files and ordinary project history alone.

Keep all voluntarily shared `navo-trial-*.json` files together. Run `node scripts/pilot-report.cjs <folder>` from the checkout. Duplicate IDs count once. A later success does not erase a blocked or assisted first attempt. Clearing browser data, switching profiles or computers can create a new ID. Match replacements manually. Do not count internal QA runs as people.
