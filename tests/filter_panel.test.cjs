const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

function mount(html = (_, ...values) => values) {
    let FilterPanel;
    class LitElement {
        isConnected = true;
        remove() { this.isConnected = false; }
    }
    runInNewContext(readFileSync(join(__dirname, '../src/page/views/filter.js'), 'utf8').replace(/^import .*;\r?\n/gm, ''), {
        LitElement, customElements: { define: (_, panel) => { FilterPanel = panel; } },
        html, confirm: () => true
    });
    return new FilterPanel();
}

test('switching away unmounts the filter panel without deleting a rule or applying a late list response', async () => {
    const panel = mount();
    const actions = [];
    panel.request = async action => { actions.push(action); return [{ id: 1 }]; };
    const pending = panel.load();
    panel.remove();
    await pending;
    assert.equal(panel.isConnected, false);
    assert.equal(panel.rules.length, 0);
    assert.deepEqual(actions, ['list']);
});

test('filter tooltips fill their columns and receive the full name and multiline text', () => {
    const columns = mount((parts, ...values) => ({ parts, values })).columns();
    const rule = { name: '规则'.repeat(40), match_text: ' a\n'.repeat(100), replace_text: ' b\n'.repeat(100) };
    for (const [label, value] of [['规则名称', rule.name], ['匹配内容', rule.match_text], ['替换内容', rule.replace_text]]) {
        const column = columns.find(col => col.label === label);
        const cell = column.render(rule);
        assert.match(column.class, /max-w-/);
        assert.match(cell.parts[0], /<ui-tooltip class="w-full" \.content=$/);
        assert.equal(cell.values[0], value);
    }
});

test('the order column shows only the position and the actions column moves rules', async () => {
    const panel = mount();
    panel.rules = [{ id: 7 }, { id: 9 }];
    const columns = panel.columns();
    assert.equal(columns.find(col => col.label === '顺序').render(panel.rules[0], 0), 1);
    const actions = columns.find(col => col.label === '操作');
    const first = actions.render(panel.rules[0], 0);
    const last = actions.render(panel.rules[1], 1);
    assert.deepEqual(first.filter(value => typeof value === 'boolean').slice(0, 2), [true, false]);
    assert.deepEqual(last.filter(value => typeof value === 'boolean').slice(0, 2), [false, true]);
    const calls = [];
    panel.request = async (action, { ids }) => { calls.push([action, ids]); return panel.rules; };
    await first.filter(value => typeof value === 'function')[1]();
    await last.filter(value => typeof value === 'function')[0]();
    assert.deepEqual(calls, [['reorder', [9, 7]], ['reorder', [9, 7]]]);
});

test('only the delete action removes a rule, and editing preserves whitespace', async () => {
    const panel = mount();
    const calls = [];
    const rule = { id: 1, name: 'test', match_text: ' a\n', replace_text: '', enabled: true };
    panel.request = async (action, body) => { calls.push([action, { ...body }]); return []; };
    panel.edit(rule);
    await panel.save({ preventDefault() {} });
    const actions = panel.columns().at(-1).render(rule, 0).filter(value => typeof value === 'function');
    await actions.at(-1)();
    assert.deepEqual(calls, [['update', rule], ['delete', { id: 1 }]]);
    assert.equal(panel.isConnected, true);
});
