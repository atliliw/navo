// Compile the browser bundle exactly as src/app/assets.rs serves it, without
// executing it, so syntax errors and duplicate top-level declarations fail the
// Node test suite before they break the whole UI at runtime.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const ROOT = path.join(__dirname, '..');
const assetsRs = fs.readFileSync(path.join(ROOT, 'src', 'app', 'assets.rs'), 'utf8');

// Mirror Rust's concat!(...) for the APP_JS constant: inline every
// include_str!("../../<path>") and decode Rust string literals.
function buildAppJs() {
  const block = assetsRs.match(/const APP_JS: &str = concat!\(([\s\S]*?)\n\);/);
  assert.ok(block, 'APP_JS concat! block exists in assets.rs');
  const body = block[1];
  const token = /include_str!\("\.\.\/\.\.\/([^"]+)"\)|"(?:[^"\\]|\\.)*"/g;
  const included = [];
  let source = '';
  let cursor = 0;
  for (const part of body.matchAll(token)) {
    const gap = body.slice(cursor, part.index).replace(/,/g, '').trim();
    assert.equal(gap, '', 'APP_JS concat! contains only include_str! calls and string literals');
    if (part[1]) {
      included.push(part[1]);
      source += fs.readFileSync(path.join(ROOT, part[1]), 'utf8');
    } else {
      source += JSON.parse(part[0]);
    }
    cursor = part.index + part[0].length;
  }
  const rest = body.slice(cursor).replace(/,/g, '').trim();
  assert.equal(rest, '', 'APP_JS concat! has no trailing tokens');
  assert.ok(included.includes('web/connection-ui.js'), 'connection UI is part of the bundle');
  return source;
}

test('concatenated browser scripts compile as one classic script', () => {
  const source = buildAppJs();
  assert.doesNotThrow(() => new vm.Script(source, { filename: 'assets/app.js' }));
});
