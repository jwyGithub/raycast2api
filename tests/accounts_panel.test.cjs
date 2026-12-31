const assert = require('node:assert/strict');
const { test } = require('node:test');
const mount = require('./support/panel.cjs');

test('account copy accepts only one request at a time and selects the requested record', async () => {
    const pending = Promise.withResolvers();
    const calls = [], copied = [];
    const panel = mount('views/accounts.js', {
        navigator: {}, message() {},
        document: {
            createElement: () => ({ control: { style: {}, select() {}, setSelectionRange() {} }, remove() {} }),
            execCommand: () => true
        }
    });
    panel.append = field => copied.push(JSON.parse(field.value));
    panel.request = (path, body, resource, options) => {
        calls.push([path, options.method]);
        return pending.promise;
    };
    const first = panel.copyAccount('a+1@test');
    const competing = panel.copyAccount('b@test');
    assert.deepEqual(calls, [['export?email=a%2B1%40test', 'GET']]);
    const a = { user: { email: 'a+1@test' } }, b = { user: { email: 'b@test' } };
    pending.resolve([b, a]);
    await Promise.all([first, competing]);
    await panel.copyAccount('b@test');
    assert.deepEqual(copied, [a, b]);
});

test('clipboard write starts during the click and receives the exported JSON later', async () => {
    const pending = Promise.withResolvers();
    let data;
    const panel = mount('views/accounts.js', {
        Blob, message() {},
        ClipboardItem: class { constructor(items) { this.items = items; } },
        navigator: { clipboard: { write: async ([item]) => {
            data = item.items['text/plain'];
            await data;
        } } }
    });
    panel.request = () => pending.promise;
    const copying = panel.copyAccount('a@test');
    assert.ok(data);
    const record = { user: { email: 'a@test' }, access_token: 'fixture' };
    pending.resolve([record]);
    await copying;
    assert.deepEqual(JSON.parse(await (await data).text()), record);
});

test('failed export releases the copy lock even if the clipboard rejects before reading the blob', async () => {
    const pending = Promise.withResolvers();
    const messages = [];
    const navigator = {};
    const panel = mount('views/accounts.js', {
        navigator, Blob, ClipboardItem: class {}, message: text => messages.push(text)
    });
    panel.request = async () => { throw Error('export failed'); };
    await panel.copyAccount('a@test');
    navigator.clipboard = { write: async () => { throw Error('denied'); } };
    panel.request = () => pending.promise;
    const copying = panel.copyAccount('a@test');
    await new Promise(setImmediate);
    pending.reject(Error('export failed again'));
    await copying;
    assert.deepEqual(messages, ['export failed', 'export failed again']);
    assert.equal(panel.copying, false);
});
