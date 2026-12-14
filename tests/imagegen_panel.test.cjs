const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

test('the workbench sends its selections to the management route and keeps the preview and cost', async () => {
    const source = readFileSync(join(__dirname, '../src/page/views/imagegen.js'), 'utf8');
    let Panel;
    runInNewContext(source.replace(/^import .*;\r?\n/gm, ''), {
        LitElement: class {},
        customElements: { define: (_, component) => { Panel = component; } },
        message() {}
    });
    const panel = new Panel();
    Object.assign(panel, { prompt: ' draw ', model: 'draw', endpoint: 'flux', account: 'artist@example.com', effort: 'high' });
    const result = { image_data_url: 'data:image/png;base64,abcd', total_cost_usd: 0.25 };
    const calls = [];
    panel.request = async (path, body) => {
        calls.push([path, { ...body }]);
        return result;
    };
    await panel.generate();
    assert.deepEqual(calls, [['workbench/generations', {
        prompt: 'draw', model: 'draw', endpoint: 'flux', account: 'artist@example.com', effort: 'high'
    }]]);
    assert.equal(panel.result, result);
    assert.equal(panel.generating, false);
});
