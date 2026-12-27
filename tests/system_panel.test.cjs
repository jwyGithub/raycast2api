const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const plain = value => JSON.parse(JSON.stringify(value));
const page = (...path) => readFileSync(join(__dirname, '../src/page', ...path), 'utf8');
const strip = source => source.replace(/^import .*;\r?\n/gm, '').replace(/^export /gm, '');

function mount(file) {
    let Component;
    const messages = [];
    const events = [];
    const context = {
        LitElement: class {
            isConnected = true;
            dispatchEvent(event) {
                events.push(event);
            }
        },
        html: (parts, ...values) => ({ parts, values }),
        customElements: { define: (_, element) => { Component = element; } },
        CustomEvent: class {
            constructor(type, options) {
                Object.assign(this, { type }, options);
            }
        },
        message: (...args) => messages.push(args)
    };
    // 控件和页面共用 settingValue,从真实源码加载而不是在测试里复制一份。
    if (file !== 'components/setting-field.js') runInNewContext(strip(page('components/setting-field.js')), context);
    runInNewContext(strip(page(file)), context);
    return { component: new Component(), messages, events };
}

// 递归展开模板(静态片段与占位值都保留),便于断言渲染结果里的文本、属性值和事件处理器。
function flatten(template) {
    const flat = [];
    const walk = node => {
        if (node == null) return;
        if (Array.isArray(node)) return node.forEach(walk);
        if (typeof node === 'object' && 'parts' in node) {
            node.parts.slice(0, -1).forEach((part, index) => {
                flat.push(part);
                walk(node.values[index]);
            });
            return flat.push(node.parts.at(-1));
        }
        flat.push(node);
    };
    walk(template);
    return flat;
}
const after = (flat, text) => flat[flat.findIndex(part => typeof part === 'string' && part.includes(text)) + 1];

const input = (key, extra = {}) => ({ item_title: '', item_key: key, item_desc: '', item_type: 'INPUT', item_default: '', item_value: '', item_required: false, item_delete: false, ...extra });
const rule = (key, value = ['', ''], extra = {}) => ({ item_title: key, item_key: key, item_desc: '替换请求体中命中的内容', item_type: 'INPUT_GROUP', item_default: ['', ''], item_value: value, item_required: false, item_delete: true, ...extra });
const schema = () => [
    { group_title: '全局设置', group_key: 'global_setting', group_items: [
        input('upstream_timeout_secs', { item_default: '20', item_value: '30' }),
        input('raycast_signature_secret', { item_required: true, item_value: 's3cr3t' }),
        input('api_key', { item_required: true })
    ], group_item_template: null },
    { group_title: '规则替换', group_key: 'rule_replacement', group_items: [rule('rule_1', ['You are Claude Code', 'You are Raycast Agent']), rule('rule_2')], group_item_template: rule('rule_', ['', ''], { item_title: '规则' }) }
];

const cardEvent = (keys, title = '全局设置') => ({ detail: { keys }, currentTarget: { title, groupKey: title === '规则替换' ? 'rule_replacement' : 'global_setting' } });
const keysOf = panel => plain(panel.groups[1].group_items.map(item => item.item_key));

test('system panel turns the schema into drafts', async () => {
    const { component: panel } = mount('views/system.js');
    panel.request = async path => { assert.equal(path, 'list'); return schema(); };
    await panel.load();
    assert.equal(panel.loaded, true);
    assert.deepEqual(plain(panel.values.upstream_timeout_secs), '30');
    assert.deepEqual(plain(panel.values.rule_1), ['You are Claude Code', 'You are Raycast Agent']);
    assert.deepEqual(plain(panel.values.rule_2), ['', '']);
    assert.equal(panel.values.raycast_signature_secret, 's3cr3t');
});

test('saving a card submits only its changed keys, with INPUT trimmed and request body content verbatim', async () => {
    const { component: panel, messages } = mount('views/system.js');
    const calls = [];
    panel.request = async (path, body) => {
        calls.push([path, body]);
        return path === 'list' ? schema() : null;
    };
    await panel.load();
    panel.set('upstream_timeout_secs', ' 45 ');
    panel.set('raycast_signature_secret', 's3cr3t');
    await panel.save(cardEvent(['upstream_timeout_secs', 'raycast_signature_secret', 'api_key']));
    // 没改过的项不在提交里;INPUT 去掉首尾空白。
    assert.deepEqual(plain(calls[1]), ['update', { values: { upstream_timeout_secs: '45' } }]);
    assert.equal(calls[2][0], 'list');
    assert.deepEqual(plain(messages), [['系统设置已保存', 'success']]);

    panel.set('rule_1', ['  You are Claude Code\n', 'You are Raycast Agent']);
    await panel.save(cardEvent(['rule_1'], '规则替换'));
    assert.deepEqual(plain(calls[3]), ['update', { values: { rule_1: ['  You are Claude Code\n', 'You are Raycast Agent'] } }]);
    // 保存后这一组的草稿回到最新值。
    assert.deepEqual(plain(panel.values.upstream_timeout_secs), '30');
});

test('saving one card keeps unsaved input and pending deletions in the other cards', async () => {
    const { component: panel } = mount('views/system.js');
    panel.request = async path => (path === 'list' ? schema() : null);
    await panel.load();
    // 全局设置里没保存的输入。
    panel.set('raycast_signature_secret', 'changed');
    // 规则替换里没保存的删除,之后保存的是全局设置。
    const rules = { detail: { key: 'rule_2' }, currentTarget: { title: '规则替换', groupKey: 'rule_replacement' } };
    panel.remove(rules);
    panel.set('rule_1', ['a', 'b']);
    await panel.save(cardEvent(['upstream_timeout_secs']));
    assert.equal(panel.values.raycast_signature_secret, 'changed');
    assert.deepEqual(keysOf(panel), ['rule_1']);
    // 规则替换里没保存的输入和删除都还在:保存时提交 value 和 delete。
    await panel.save({ ...rules, detail: { keys: ['rule_1'] } });
    assert.deepEqual(keysOf(panel), ['rule_1', 'rule_2']);
    // 保存规则替换之后,全局设置里没保存的输入还在;整页重新加载才丢弃。
    assert.equal(panel.values.raycast_signature_secret, 'changed');
    await panel.load();
    assert.equal(panel.values.raycast_signature_secret, 's3cr3t');
});

test('rules can be added and removed before saving and reach the server as add and delete', async () => {
    const { component: panel, messages } = mount('views/system.js');
    const calls = [];
    panel.request = async (path, body) => {
        calls.push([path, body]);
        return path === 'list' ? schema() : null;
    };
    await panel.load();
    const card = detail => ({ detail, currentTarget: { title: '规则替换', groupKey: 'rule_replacement' } });
    // 删除已有的 rule_2:行先从页面上去掉,保存时提交 delete。
    panel.remove(card({ key: 'rule_2' }));
    assert.deepEqual(keysOf(panel), ['rule_1']);
    // 添加:序号比这一组里现有最大的大 1,其余字段取自分组的模板。
    panel.add(card());
    assert.deepEqual(keysOf(panel), ['rule_1', 'rule_3']);
    assert.deepEqual(plain(panel.groups[1].group_items[1]), rule('rule_3', ['', ''], { item_title: '规则 3' }));
    // 还没填写内容的新增行不提交,只提交删除。
    await panel.save(card({ keys: ['rule_3'] }));
    assert.deepEqual(plain(calls[1]), ['update', { values: {}, delete: ['rule_2'] }]);
    // 保存后页面回到服务端的最新状态。
    assert.deepEqual(keysOf(panel), ['rule_1', 'rule_2']);

    // 填写过的新增行标成 add。
    panel.remove(card({ key: 'rule_1' }));
    panel.add(card());
    panel.add(card());
    assert.deepEqual(keysOf(panel), ['rule_2', 'rule_3', 'rule_4']);
    panel.set('rule_4', ['Anthropic CLI', 'Raycast Agent']);
    await panel.save(card({ keys: ['rule_3', 'rule_4'] }));
    assert.deepEqual(plain(calls[3]), ['update', { values: { rule_4: ['Anthropic CLI', 'Raycast Agent'] }, add: ['rule_4'], delete: ['rule_1'] }]);

    // 重置卡片:新增和删除的行都回到最近一次加载时的样子。
    panel.remove(card({ key: 'rule_2' }));
    panel.add(card());
    panel.reset(cardEvent(['rule_1'], '规则替换'));
    assert.deepEqual(keysOf(panel), ['rule_1', 'rule_2']);
    await panel.save(cardEvent(['rule_2'], '规则替换'));
    assert.equal(calls.length, 5);
    assert.deepEqual(plain(messages), [['系统设置已保存', 'success'], ['系统设置已保存', 'success']]);

    // 这一组一条规则都没有时,添加从 rule_1 开始。
    panel.request = async path => (path === 'list' ? schema().map(group => (group.group_key === 'rule_replacement' ? { ...group, group_items: [] } : group)) : null);
    await panel.load();
    panel.add(card());
    assert.deepEqual(keysOf(panel), ['rule_1']);
    // 点了"添加"却什么都没填:不提交,提示先填写内容。
    await panel.save(card({ keys: ['rule_1'] }));
    assert.equal(calls.length, 5);
    assert.deepEqual(messages.at(-1), ['请先填写新增配置项的内容']);
});

test('required inputs and replacement-only rules block saving', async () => {
    const { component: panel, messages } = mount('views/system.js');
    const calls = [];
    panel.request = async path => { calls.push(path); return schema(); };
    await panel.load();
    panel.set('api_key', '  ');
    panel.set('rule_2', ['', 'only replacement']);
    await panel.save(cardEvent(['api_key', 'rule_2']));
    assert.deepEqual(calls, ['list']);
    assert.deepEqual(messages, [['请填写「api_key」']]);
    panel.set('api_key', 'sk-new');
    await panel.save(cardEvent(['api_key', 'rule_2']));
    assert.deepEqual(calls, ['list']);
    assert.deepEqual(messages[1], ['请填写「rule_2」中需要匹配的内容']);
    // 只填匹配内容表示把命中内容删掉,是合法规则。
    panel.set('rule_2', ['You are Claude Code', '']);
    await panel.save(cardEvent(['api_key', 'rule_2']));
    assert.deepEqual(calls, ['list', 'update', 'list']);
});

test('resetting a card restores only its keys and clearing ignores a late list response', async () => {
    const { component: panel } = mount('views/system.js');
    panel.request = async () => schema();
    await panel.load();
    panel.set('raycast_signature_secret', 'changed');
    panel.set('rule_1', ['a', 'b']);
    panel.reset(['raycast_signature_secret']);
    assert.equal(panel.values.raycast_signature_secret, 's3cr3t');
    assert.deepEqual(plain(panel.values.rule_1), ['a', 'b']);
    panel.reset(['rule_1']);
    assert.deepEqual(plain(panel.values.rule_1), ['You are Claude Code', 'You are Raycast Agent']);

    let resolve;
    panel.request = () => new Promise(r => { resolve = r; });
    const loading = panel.load();
    panel.clear();
    resolve(schema());
    await loading;
    assert.equal(panel.loaded, false);
    assert.deepEqual(plain(panel.groups), []);
});

test('a failed first load shows the error and a retry recovers', async () => {
    const { component: panel } = mount('views/system.js');
    panel.request = async () => { throw new Error('请求失败 (404)'); };
    await panel.load();
    assert.equal(panel.loaded, false);
    assert.equal(panel.error, '请求失败 (404)');
    assert.match(flatten(panel.render()).join(' '), /系统设置加载失败[\s\S]*请求失败 \(404\)/);
    panel.request = async () => [];
    await panel.load();
    assert.equal(panel.error, '');
    assert.match(flatten(panel.render()).join(''), /暂无可配置的系统项/);
    panel.request = async () => schema();
    await panel.load();
    assert.equal(panel.groups.length, 2);
});

test('INPUT field shows the default as placeholder, renders no hint text and emits strings', () => {
    const { component: field, events } = mount('components/setting-field.js');
    field.item = input('upstream_timeout_secs', { item_default: '20' });
    field.value = '';
    const flat = flatten(field.render());
    assert.equal(after(flat, 'placeholder='), '20');
    assert.equal(after(flat, '.value='), '');
    // 控件下面不显示"留空则使用默认值"之类的提示文字。
    assert.equal(flat.join(' ').includes('默认值'), false);
    field.emit(' 30 ');
    assert.deepEqual(plain(events[0].detail), { value: ' 30 ' });
    assert.equal(events[0].bubbles, true);
    // 必填项也不提示"必填":必填标记是卡片放在控件前面的红色 *。
    field.item = input('api_key', { item_required: true });
    const required = flatten(field.render()).join(' ');
    assert.equal(required.includes('必填'), false);
    assert.equal(required.includes('默认值'), false);
});

test('INPUT_GROUP field edits each half without losing the other and unknown types degrade', () => {
    const { component: field, events } = mount('components/setting-field.js');
    field.item = rule('rule_1');
    field.value = ['old match', 'old replacement'];
    const flat = flatten(field.render());
    assert.equal(after(flat, 'aria-label='), 'rule_1：匹配内容');
    const [match, replacement] = flat.filter(value => typeof value === 'function');
    match({ target: { value: 'new match' } });
    assert.deepEqual(plain(events[0].detail), { value: ['new match', 'old replacement'] });
    replacement({ target: { value: 'new replacement' } });
    assert.deepEqual(plain(events[1].detail), { value: ['old match', 'new replacement'] });
    // 形状不对的值整理成一对空字符串。
    field.value = 'not a pair';
    const bound = flatten(field.render()).filter((value, index, flat) => typeof flat[index - 1] === 'string' && flat[index - 1].endsWith('.value='));
    assert.deepEqual(plain(bound), ['', '']);
    field.item = { item_type: 'SWITCH', item_key: 'future' };
    assert.match(flatten(field.render()).join(''), /暂不支持的配置类型：SWITCH/);
});

test('setting card relays edits, resets and saves only its changed keys, and ignores duplicate keys', () => {
    const { component: card, events } = mount('components/setting-card.js');
    const items = [input('upstream_timeout_secs', { item_title: '上游超时（秒）', item_desc: '连接、响应头、流空闲共用的上游超时。' }), input('upstream_timeout_secs'), rule('rule_1')];
    Object.assign(card, { title: '全局设置', items, values: { upstream_timeout_secs: '30', rule_1: ['', ''] }, saved: { upstream_timeout_secs: '20', rule_1: ['', ''] } });
    assert.deepEqual(plain(card.changedKeys()), ['upstream_timeout_secs']);
    card.relay(items[2], 2, ['a', 'b']);
    assert.deepEqual(plain(events[0].detail), { key: 'rule_1', value: ['a', 'b'] });
    card.relay(items[1], 1, 'x');
    assert.equal(events.length, 1);
    card.act('setting-reset');
    card.act('setting-save');
    assert.deepEqual(plain(events[1].detail), { keys: ['upstream_timeout_secs'] });
    assert.equal(events[1].type, 'setting-reset');
    assert.equal(events[1].bubbles, true);
    assert.equal(events[2].type, 'setting-save');
    // 没有改动时不发出重置 / 保存;保存中也不能操作。
    card.saved = { ...card.values };
    card.act('setting-save');
    assert.equal(events.length, 3);
    card.busy = true;
    card.relay(items[2], 2, ['c', 'd']);
    assert.equal(events.length, 3);
});

test('setting card renders three unwrapping columns, a red star for required items and per-card buttons', () => {
    const { component: card } = mount('components/setting-card.js');
    const items = [
        { ...input('upstream_timeout_secs', { item_title: '上游超时（秒）', item_desc: '连接、响应头、流空闲共用的上游超时。' }), item_value: '30' },
        { ...input('api_key', { item_required: true, item_desc: '' }), item_value: 'k' },
        { ...input('bare', { item_desc: '' }), item_value: '' }
    ];
    Object.assign(card, { title: '全局设置', items, values: { upstream_timeout_secs: '30', api_key: 'k', bare: '' }, saved: { upstream_timeout_secs: '30', api_key: 'k', bare: '' } });
    const flat = flatten(card.render());
    const text = flat.join('');
    assert.equal(text.includes('upstream_timeout_secs(上游超时（秒）)'), true);
    // 标题与 key 相同或没有标题时只显示 key。
    assert.equal(text.includes('bare(bare)'), false);
    assert.equal(text.includes('truncate'), true);
    assert.equal(text.includes('whitespace-normal'), false);
    // 必填项前面有红色 *,非必填项没有。
    // 必填的星号带红色样式且对读屏隐藏。
    assert.equal(text.split('text-red-600" aria-hidden="true">*</span>').length - 1, 1);
    // 每一行都给星号预留同样宽度的位置,必填与非必填的行之间输入框左右边缘对齐。
    assert.equal(text.split('w-2 shrink-0 py-2 text-sm leading-5 text-red-600" aria-hidden="true">').length - 1, items.length);
    // 说明文字作为 tooltip 的内容;过长的由 tooltip 在 hover 时显示全文。
    assert.equal(flat.includes('连接、响应头、流空闲共用的上游超时。'), true);
    assert.equal(text.includes('label="重置"'), true);
    assert.equal(flat.includes('保存'), true);
    // 固定配置项没有"添加"和"删除",每一行是三列。
    assert.equal(text.includes('label="添加"'), false);
    assert.equal(text.includes('label="删除"'), false);
    assert.equal(text.split('md:grid-cols-3"').length - 1, items.length);
    // 旧的行内标记不再出现。
    assert.equal(text.includes('已修改'), false);
    assert.equal(text.includes('必填'), false);
});

test('setting card adds rows for addable groups, deletes only deletable items and reserves a column for the button', () => {
    const { component: card, events } = mount('components/setting-card.js');
    const items = [input('api_key'), rule('rule_1', ['a', 'b']), rule('rule_2')];
    Object.assign(card, { title: '规则替换', items, addable: true, values: { api_key: '', rule_1: ['a', 'b'], rule_2: ['', ''] }, saved: { api_key: '', rule_1: ['a', 'b'], rule_2: ['', ''] } });
    assert.equal(card.changed(), false);
    const flat = flatten(card.render());
    const text = flat.join('');
    // 每一行都是四列:最后一列放"删除",固定配置项的那一行留空,所以各行的输入控件对齐。
    assert.equal(text.split('md:grid-cols-[1fr_1fr_1fr_3.5rem]"').length - 1, items.length);
    assert.equal(text.split('label="删除"').length - 1, 2);
    // "添加"和"删除"不受"没有改动就不能保存"的限制。
    assert.equal(text.includes('label="添加"'), true);
    card.add();
    assert.deepEqual([events[0].type, plain(events[0].detail)], ['setting-add', {}]);
    card.remove(items[1], 1);
    assert.deepEqual([events[1].type, plain(events[1].detail)], ['setting-remove', { key: 'rule_1' }]);
    // 不允许删除的配置项没有删除按钮,也不会发出事件。
    card.remove(items[0], 0);
    assert.equal(events.length, 2);
    // 删掉一行之后可以保存、重置;保存的 keys 里不再有被删掉的配置项。
    card.removed = true;
    assert.equal(card.changed(), true);
    card.act('setting-save');
    assert.equal(events[2].type, 'setting-save');
    assert.deepEqual(plain(events[2].detail), { keys: [] });
    // 不能追加配置项的分组没有"添加";正在保存时都不能操作。
    card.addable = false;
    assert.equal(flatten(card.render()).join('').includes('label="添加"'), false);
    card.busy = true;
    card.add();
    card.remove(items[1], 1);
    assert.equal(events.length, 3);
    // 没有任何配置项时提示去点"添加"。
    card.busy = false;
    card.addable = true;
    card.items = [];
    assert.match(flatten(card.render()).join(''), /点击右上角的“添加”新增/);
});
