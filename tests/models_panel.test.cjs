const assert = require('node:assert/strict');
const { test } = require('node:test');
const mount = require('./support/panel.cjs');

test('manual refresh blocks competing queries until the current page is reloaded', async () => {
    const refresh = Promise.withResolvers(), list = Promise.withResolvers();
    const calls = [], messages = [];
    const panel = mount('views/models.js', { message: (...args) => messages.push(args) });
    Object.assign(panel, { page: 2, pages: 3, provider: 'test' });
    panel.request = (path, body) => {
        calls.push([path, body.page, body.provider_brand]);
        return path === 'refresh' ? refresh.promise : list.promise;
    };
    const pending = panel.load(true);
    panel.search();
    panel.reset();
    panel.changePage(3);
    panel.load();
    panel.load(true);
    assert.equal(calls.length, 1);
    refresh.resolve({ total: 30 });
    await new Promise(setImmediate);
    assert.equal(panel.loading, true);
    assert.deepEqual(messages, []);
    assert.deepEqual(calls[1], ['list', 2, 'test']);
    list.resolve({ items: [{ id: 'new' }], total: 30, total_pages: 2 });
    await pending;
    assert.equal(panel.items[0].id, 'new');
    assert.equal(panel.loading, false);
    assert.deepEqual(messages, [['缓存已刷新，共 30 个模型', 'success']]);
});

test('failed refresh keeps existing rows and allows retry', async () => {
    const panel = mount('views/models.js', { message() {} });
    panel.items = [{ id: 'old' }];
    panel.request = async () => { throw Error('upstream failed'); };
    await panel.load(true);
    assert.equal(panel.items[0].id, 'old');
    assert.equal(panel.error, 'upstream failed');
    panel.request = async () => ({ items: [{ id: 'new' }] });
    await panel.load();
    assert.equal(panel.items[0].id, 'new');
});
