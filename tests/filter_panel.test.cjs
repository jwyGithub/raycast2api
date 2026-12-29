const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

function mount(html = (_, ...values) => values, globals = {}) {
    let FilterPanel;
    class LitElement {
        isConnected = true;
        remove() { this.isConnected = false; }
    }
    const code = ['components/filter-hits.js', 'views/filter.js'].map(path =>
        readFileSync(join(__dirname, '../src/page', path), 'utf8').replace(/^import .*;\r?\n/gm, '').replace(/^export /gm, '')
    ).join('\n');
    runInNewContext(code, {
        LitElement, customElements: { define: (_, panel) => { FilterPanel = panel; } },
        html, confirm: () => true, ...globals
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

test('both match modes keep scopes in a single-line info tooltip, even for one scope', () => {
    const panel = mount((parts, ...values) => ({ parts, values }));
    const column = panel.columns().find(col => col.label === '模式 / 作用范围');
    for (const [match_mode, label, scopes, expected] of [
        ['literal', '字面量', ['instructions'], '附加系统指令'],
        ['regex', '正则表达式', ['user', 'assistant', 'tool'], '用户消息、助手消息、工具返回']
    ]) {
        const { parts, values } = column.render({ match_mode, scopes });
        assert.match(parts[0], /inline-flex.*whitespace-nowrap/);
        assert.equal(values[0], label);
        assert.match(parts[1], /<ui-tooltip always info="作用范围" \.content=$/);
        assert.equal(values[1], expected);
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
    const rule = { id: 1, name: 'test', match_text: ' a\n', replace_text: '', match_mode: 'regex', scopes: ['user'], enabled: true };
    panel.request = async (action, body) => { calls.push([action, { ...body }]); return []; };
    panel.edit({ ...rule, hit_count: 5, sort_order: 1 });
    await panel.save({ preventDefault() {} });
    const actions = panel.columns().at(-1).render(rule, 0).filter(value => typeof value === 'function');
    await actions.at(-1)();
    assert.deepEqual(calls, [['update', rule], ['delete', { id: 1 }]]);
    assert.equal(panel.isConnected, true);
});

test('new rules target instructions only and require at least one scope', async () => {
    const panel = mount();
    panel.edit();
    assert.equal(panel.form.match_mode, 'literal');
    assert.deepEqual(Array.from(panel.form.scopes), ['instructions']);
    panel.form.match_text = 'x';
    panel.form.scopes = [];
    await panel.save({ preventDefault() {} });
    assert.match(panel.error, /作用范围/);
    assert.equal(panel.columns().find(c => c.label === '近 7 天命中').render({ hit_count: 0 }), 0);
});

test('only regex mode offers examples and each fills both fields with an explanation', () => {
    const panel = mount((parts, ...values) => ({ parts, values }), { confirm: () => assert.fail('empty draft') });
    const editor = () => panel.renderEditor().values.at(-2);
    const examples = () => editor().values.find(value => value?.parts?.[0].includes('插入示例'));
    panel.edit();
    assert.equal(examples(), undefined);
    const modes = editor().values.find(Array.isArray);
    modes.find(mode => mode.values.includes('正则表达式')).values[1]();
    const buttons = examples().values[0];
    const expected = [
        ['忽略大小写', '(?i)Claude Code', 'Raycast Agent', 'CLAUDE CODE → Raycast Agent'],
        ['匹配空白', String.raw`You\s+are\s+Claude\s+Code`, 'You are Raycast Agent', 'You   are Claude   Code → You are Raycast Agent'],
        ['保留版本号', String.raw`Claude Code v(\d+)`, 'Raycast Agent v$1', 'Claude Code v12 → Raycast Agent v12'],
        ['删除整行', String.raw`(?m)^Debug:[^\r\n]*\r?\n?`, '', '替换内容留空，删除「Debug: on」所在的整行。']
    ];
    for (const [label, pattern, replacement, effect] of expected) {
        panel.edit();
        panel.form.match_mode = 'regex';
        const button = buttons.find(item => item.values[1] === label);
        assert.match(button.parts[0], /type="button"/);
        button.values[0]();
        assert.equal(panel.form.match_text, pattern);
        assert.equal(panel.form.replace_text, replacement);
        assert.ok(editor().values.includes(effect));
        const form = editor();
        form.values[form.parts.findIndex(part => part.includes('input-id="filter-match"')) + 1]({ target: { value: 'custom' } });
        assert.ok(!editor().values.includes(effect));
    }
});

test('inserting an example confirms overwrites, preserves rule settings and waits for save', async () => {
    let accept = false;
    const panel = mount(undefined, { confirm: () => accept });
    const example = { label: '示例', match_text: 'abc', replace_text: 'xyz' };
    const rule = { id: 4, name: '原规则', match_mode: 'regex', scopes: ['user'], enabled: false, match_text: '', replace_text: ' ' };
    const calls = [];
    panel.request = async (action, body) => { calls.push([action, { ...body }]); return []; };
    panel.edit(rule);
    panel.insertExample(example);
    assert.deepEqual({ ...panel.form }, rule);
    accept = true;
    panel.insertExample(example);
    assert.equal(calls.length, 0);
    await panel.save({ preventDefault() {} });
    assert.deepEqual(calls, [['update', { ...rule, match_text: 'abc', replace_text: 'xyz' }]]);
});

test('preview runs with the selected scope without replacing the rule list', async () => {
    const panel = mount();
    panel.rules = [{ id: 9 }];
    panel.preview = { scope: 'tool', text: ' x\n' };
    const result = { text: ' \n', hits: [{ id: 9, count: 1, scopes: { tool: 1 }, match_mode: 'literal' }] };
    panel.request = async (action, body) => {
        assert.equal(action, 'preview');
        assert.equal(body.scope, 'tool');
        assert.equal(body.text, ' x\n');
        return result;
    };
    const footer = panel.renderPreview().at(-1);
    await footer.at(-1)();
    assert.equal(panel.preview.result, result);
    assert.equal(panel.rules[0].id, 9);
    const content = panel.renderPreview().at(-2);
    assert.ok(content.at(-1).includes(' \n'));
    content.find(Array.isArray)[0].find(v => typeof v === 'function')();
    assert.equal(panel.preview.scope, 'instructions');
    assert.equal(panel.preview.result, undefined);
});

test('new and existing rules pair the labelled match and replacement editors in the same responsive grid', () => {
    const panel = mount((parts, ...values) => ({ parts, values }));
    for (const rule of [undefined, { id: 7, match_mode: 'regex', scopes: ['user'], match_text: 'abc', replace_text: 'xyz' }]) {
        panel.edit(rule);
        const editor = panel.renderEditor();
        const form = editor.values.at(-2).parts.join('');
        const [settings, editors] = form.split('md:grid-cols-2');
        assert.match(settings, /规则名称.*匹配模式.*作用范围.*启用规则/s);
        assert.doesNotMatch(settings, /<ui-textarea/);
        assert.equal(editors.match(/rows="12"/g)?.length, 2);
        assert.match(form, /for="filter-match"[\s\S]*input-id="filter-match"[\s\S]*for="filter-replace"[\s\S]*input-id="filter-replace"/);
    }
});

test('the editor and preview offer the same four opt-in tool scopes', () => {
    const panel = mount();
    panel.edit();
    panel.preview = { scope: 'instructions', text: '' };
    const labels = ['工具描述', '工具参数说明', '历史调用参数', '工具名称'];
    const hints = [/输入语法/, /description/, /字符串值/, /须唯一/];
    const options = panel.renderEditor().at(-2).filter(Array.isArray).flat();
    assert.equal(options.find(option => option[2] === '用户消息')[3], '');
    for (const [i, scope] of ['tool_description', 'tool_parameters', 'tool_arguments', 'tool_name'].entries()) {
        const checkbox = panel.renderEditor().at(-2).filter(Array.isArray).flat().find(option => option[2] === labels[i]);
        assert.equal(checkbox[0], false);
        assert.equal(checkbox[2], labels[i]);
        assert.match(checkbox[3], hints[i]);
        checkbox[1]({ target: { checked: true } });
        assert.equal(panel.form.scopes.at(-1), scope);
        const radio = panel.renderPreview().at(-2).find(Array.isArray)[4 + i];
        assert.equal(radio[2], labels[i]);
        radio[1]();
        assert.equal(panel.preview.scope, scope);
    }
});

test('export downloads the ordered configuration and importing it appends after confirmation', async () => {
    let file, prompt, notice, clicked, revoked;
    const link = { click() { clicked = true; } };
    const panel = mount(undefined, {
        Blob, document: { createElement: () => link }, setTimeout: fn => fn(),
        URL: { createObjectURL: blob => { file = blob; return 'blob:rules'; }, revokeObjectURL: url => { revoked = url; } },
        confirm: text => { prompt = text; return true; }, message: text => { notice = text; }
    });
    const config = { rules: [{ match_text: 'a', enabled: false }, { match_text: 'b', scopes: ['tool_name'] }] };
    panel.rules = [{ id: 9 }];
    const actions = [];
    panel.request = async (action, body) => {
        actions.push(action);
        if (action === 'export') return config;
        return [...panel.rules, ...body.rules];
    };
    await panel.submit('export', {});
    assert.deepEqual(panel.rules, [{ id: 9 }]);
    assert.equal(link.download, 'filter-rules.json');
    assert.equal(clicked, true);
    assert.equal(revoked, 'blob:rules');
    assert.deepEqual(JSON.parse(await file.text()), config);
    const input = { files: [file], value: 'filter-rules.json' };
    await panel.importRules(input);
    assert.equal(input.value, '');
    assert.match(prompt, /追加 2 条规则，其中 1 条会立即启用/);
    assert.match(notice, /已追加 2 条/);
    assert.deepEqual(actions, ['export', 'import']);
    assert.deepEqual(panel.rules.map(rule => rule.match_text), [undefined, 'a', 'b']);
});

test('invalid, empty and cancelled files never reach the import API', async () => {
    const notices = [];
    const panel = mount(undefined, { confirm: () => false, message: text => notices.push(text) });
    panel.rules = [{ id: 1 }];
    let requests = 0;
    panel.request = async () => { requests++; return []; };
    for (const text of ['{', '{"rules":[]}', '{"rules":[{"match_text":"a"}]}']) {
        await panel.importRules({ files: [{ text: async () => text }] });
    }
    assert.equal(notices.length, 2);
    assert.equal(requests, 0);
    assert.deepEqual(panel.rules, [{ id: 1 }]);
});
