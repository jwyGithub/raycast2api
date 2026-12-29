const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const source = ['components/clipboard.js', 'components/filter-hits.js', 'views/logs.js'].map(path =>
    readFileSync(join(__dirname, '../src/page', path), 'utf8').replace(/^export /gm, '')
).join('\n');

function mount(globals) {
    let Element;
    runInNewContext(source.replace(/^import .*;\r?\n/gm, ''), {
        LitElement: class { isConnected = true; },
        html: (parts, ...values) => ({ parts, values }),
        customElements: { define: (_, element) => { Element = element; } },
        message() {},
        ...globals
    });
    return new Element();
}

test('upstream size shows a tooltip with per-rule hits and the total occurrence count', () => {
    const column = mount().columns().find(col => col.label === '上游大小');
    assert.equal(column.render({ upstream_bytes: 512 }), '512 B');
    assert.equal(column.render({ upstream_bytes: 512, filter_hits: [] }), '512 B');
    const badge = column.render({ upstream_bytes: 1024, filter_hits: [
        { id: 1, name: '名称', match_mode: 'literal', count: 3, scopes: { instructions: 1, user: 2 } },
        { id: 2, name: '', match_mode: 'regex', count: 2, scopes: { tool: 2 } }
    ] });
    assert.match(badge.parts.join(''), /ui-tooltip always/);
    assert.match(badge.parts.join(''), /slot="content"/);
    assert.equal(badge.values[0], '1.0 KB');
    assert.equal(badge.values[1], 5);
    const list = badge.values.at(-1);
    assert.match(list.parts[0], /<ul/);
    const [first, second] = list.values[0];
    assert.match(first.parts[0], /<li>/);
    assert.ok(first.values.includes('名称'));
    assert.ok(first.values.includes('附加系统指令 1 次、用户消息 2 次'));
    assert.ok(second.values.includes('未命名规则'));
    assert.ok(second.values.includes('正则表达式'));
});

test('the hit tooltip opens on hover or click without truncating the badge and Escape closes it', async () => {
    let Tooltip;
    const code = readFileSync(join(__dirname, '../src/page/components/tooltip.js'), 'utf8');
    runInNewContext(code.replace(/^import .*;\r?\n/gm, ''), {
        LitElement: class { isConnected = true; }, customElements: { define: (_, element) => { Tooltip = element; } },
        html: (parts, ...values) => key => values[parts.findIndex(part => part.endsWith(key))],
        css: () => {}, window: {}, clearTimeout, motionEnabled: () => false,
        offset() {}, flip() {}, shift() {}, autoUpdate() {}, computePosition: async () => ({ x: 0, y: 0 })
    });
    let open = false;
    const tip = { style: {}, matches: () => open, showPopover() { open = true; }, hidePopover() { open = false; } };
    const trigger = { clientWidth: 20, scrollWidth: 20 };
    const tooltip = new Tooltip();
    tooltip.shadowRoot = { querySelector: selector => selector === '.trigger' ? trigger : tip };
    tooltip.content = 'short';
    await tooltip.show();
    assert.equal(open, false);
    tooltip.always = true;
    tooltip.content = undefined;
    const handler = tooltip.render();
    for (const key of ['@mouseenter=', '@click=', '@focus=']) {
        await handler(key).call(tooltip);
        assert.equal(open, true);
        handler('@keydown=')({ key: 'Escape' });
        assert.equal(open, false);
    }
});

test('each active tab copies headers and body from separate regions', async () => {
    const copied = [];
    const panel = mount({ navigator: { clipboard: { writeText: async text => copied.push(text) } } });
    panel.detail = {
        inbound_headers: 'x-client: cli', inbound_json: '{"model":"m"}',
        upstream_headers: 'accept: application/json', upstream_json: '{"model":"upstream"}',
        response_headers: 'content-type: text/event-stream', response_text: 'first\nsecond'
    };
    for (const tab of ['inbound_json', 'upstream_json', 'response_text']) {
        panel.detailTab = tab;
        const regions = panel.renderDetailContent().values;
        assert.equal(regions.length, 2);
        for (const region of regions) {
            assert.match(region.parts.join(''), /<svg/);
            assert.match(region.parts.join(''), /<pre\s+class="[^"]*overflow-auto/);
            assert.ok(region.values.includes(false));
            await region.values.find(value => typeof value === 'function')();
        }
    }
    assert.deepEqual(copied, [
        'x-client: cli', '{\n  "model": "m"\n}',
        'accept: application/json', '{\n  "model": "upstream"\n}',
        'content-type: text/event-stream', 'first\nsecond'
    ]);
    panel.detail = { response_text: 'legacy' };
    const [headers, body] = panel.renderDetailContent().values;
    assert.ok(headers.values.includes('暂无记录'));
    assert.ok(headers.values.includes(true));
    await body.values.find(value => typeof value === 'function')();
    assert.equal(copied.at(-1), 'legacy');
});

test('clipboard fallback selects the text inside the modal dialog', async () => {
    let appended;
    const notifications = [];
    const dialog = { open: true, append: input => { appended = input; } };
    const input = { control: { style: {}, select() {}, setSelectionRange() {} }, remove() { appended = null; } };
    const panel = mount({
        navigator: {},
        document: {
            createElement: () => input,
            execCommand: command => {
                assert.equal(command, 'copy');
                assert.equal(appended.value, 'headers and body');
                return true;
            }
        },
        message: (...args) => notifications.push(args)
    });
    panel.querySelector = () => dialog;
    await panel.copyDetail('headers and body');
    assert.equal(appended, null);
    assert.deepEqual(notifications, [['已复制到剪贴板', 'success']]);
});
