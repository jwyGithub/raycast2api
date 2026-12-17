//! The workbench endpoint dropdown must offer exactly the tool set the
//! gateway injects upstream: `endpointLabels` keys in imagegen.js are the
//! display names for `IMAGE_ENDPOINTS`, and `endpointLabels[e] || e` degrades
//! gracefully — but a key that drifts away from `IMAGE_TOOLS` silently shows
//! a raw tool name (or, worse, a renamed tool loses its label). Pin the set
//! equality here so the doc's cross-check claim is a contract, not a memory.
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');

const toolsSource = readFileSync(join(__dirname, '../src/raycast/builder/tools.rs'), 'utf8');
const panelSource = readFileSync(join(__dirname, '../src/page/views/imagegen.js'), 'utf8');

test('workbench endpointLabels keys mirror IMAGE_TOOLS exactly', () => {
    const tools = toolsSource
        .match(/IMAGE_TOOLS: \[&str; \d+\] = \[([\s\S]*?)\];/)[1]
        .match(/"([^"]+)"/g)
        .map(name => name.slice(1, -1));
    const labels = panelSource.match(/const endpointLabels = \{([\s\S]*?)\};/)[1];
    const keys = [...labels.matchAll(/(?:'([^']+)'|([a-z_]+)):/g)].map(m => m[1] || m[2]);
    assert.deepEqual(
        [...keys].sort(),
        [...tools].sort(),
        'endpointLabels keys and IMAGE_TOOLS must be the same set'
    );
    assert.equal(new Set(keys).size, keys.length, 'endpointLabels has no duplicate keys');
});
