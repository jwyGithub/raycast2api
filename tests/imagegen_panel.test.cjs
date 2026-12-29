const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const image_url = '/v1/vision/images/' + 'a'.repeat(32);
const source = readFileSync(join(__dirname, '../src/page/views/imagegen.js'), 'utf8');

function workbench() {
    let Panel, tick, now = 0;
    const previews = [];
    const handlers = [];
    runInNewContext(source.replace(/^import .*;\r?\n/gm, ''), {
        LitElement: class {}, customElements: { define: (_, component) => { Panel = component; } },
        message() {},
        previewImage(src, options) { previews.push({ src, options }); },
        closeImagePreview() {},
        html: (parts, ...values) =>
            String.raw(
                { raw: parts },
                ...values.map(v => {
                    if (typeof v === 'function') {
                        handlers.push(v);
                        return `__fn_${handlers.length - 1}__`;
                    }
                    return Array.isArray(v) ? v.join('') : v ?? '';
                })
            ),
        AbortController, TextDecoder, URL,
        FileReader: class {
            readAsDataURL(file) {
                this.result = file.dataUrl || `data:${file.type};base64,MOCK`;
                queueMicrotask(() => this.onload?.());
            }
        },
        performance: { now: () => now },
        setInterval(fn) { tick = fn; return fn; },
        clearInterval(fn) { if (tick === fn) tick = null; }
    });
    const panel = new Panel();
    Object.assign(panel, { prompt: ' draw ', model: 'draw', endpoint: 'flux', account: 'artist@example.com', effort: 'high' });
    const calls = [];
    panel.request = async (path, body, options) => {
        const call = { path, body, options };
        calls.push(call);
        if (options.method === 'GET') return new Blob(['image']);
        return { body: new ReadableStream({ start(controller) { call.stream = controller; } }) };
    };
    const send = async (event, data) => {
        const bytes = new TextEncoder().encode('event: ' + event + '\r\ndata: ' + JSON.stringify(data) + '\r\n\r\n');
        const stream = calls.findLast(c => c.stream).stream;
        for (const byte of bytes) stream.enqueue(Uint8Array.of(byte));
        await new Promise(resolve => setImmediate(resolve));
    };
    return { panel, calls, send, previews, handlers, advance(ms) { now += ms; tick?.(); } };
}

test('workbench shows live stages and loads the preview before final cost arrives', async () => {
    const { panel, calls, send, advance } = workbench();
    const run = panel.generate();
    assert.match(panel.render(), />[\s\n]*停止[\s\n]*</);
    assert.equal(calls[0].path, 'workbench/generations');
    assert.equal(calls[0].options.accept, 'text/event-stream');
    assert.deepEqual({ ...calls[0].body }, {
        prompt: 'draw', model: 'draw', endpoint: 'flux', account: 'artist@example.com', effort: 'high'
    });
    await send('started', { request_id: 'abc', model: 'draw', endpoint: 'flux' });
    await send('progress', { stage: 'waiting', attempt: 1, account: panel.account });
    await send('progress', { stage: 'preparing' });
    assert.match(panel.renderPreview(), /正在准备生图/);
    await send('progress', { stage: 'generating', size: '1024x1536', count: 1 });
    advance(65000);
    await send('progress', { stage: 'ping' });
    assert.match(panel.renderPreview(), /01:05.*正在生成图片.*1024 × 1536.*1 张.*心跳/s);
    await send('progress', { stage: 'downloading' });
    assert.match(panel.renderPreview(), /正在下载图片/);
    await send('image', { image_url });
    assert.equal(calls[1].path, image_url);
    assert.equal(calls[1].options.signal, calls[0].options.signal);
    assert.match(panel.preview, /^blob:/);
    assert.equal(panel.generating, true);
    await send('completed', { image_url, total_cost_usd: 0.25 });
    await run;
    advance(10000);
    assert.equal(panel.elapsed, 65);
    assert.equal(panel.result.total_cost_usd, 0.25);
    assert.equal(panel.generating, false);
    const next = panel.generate();
    assert.match(panel.renderPreview(), /上次同配置用时 01:05/);
    calls[2].stream.close();
    await next;
    assert.match(panel.failure, /中断/);
});

test('cancel releases the panel immediately and late events cannot replace a new attempt', async () => {
    const { panel, calls, send, advance } = workbench();
    const old = panel.generate();
    panel.cancel();
    assert.equal(calls[0].options.signal.aborted, true);
    assert.equal(panel.generating, false);
    assert.match(panel.renderPreview(), /已停止等待/);
    const next = panel.generate();
    await send('started', { request_id: 'new' });
    await send('progress', { stage: 'waiting', attempt: 2, account: 'second@example.com' });
    calls[0].stream.error(new Error('late error'));
    await old;
    advance(3000);
    assert.match(panel.renderPreview(), /00:03.*second@example.com.*第 2 次尝试/s);
    await send('error', { message: '想要什么风格？' });
    await next;
    assert.equal(panel.failure, '想要什么风格？');
    assert.equal(panel.generating, false);
});

test('a late stream failure preserves the preview until reset', async () => {
    const { panel, send } = workbench();
    const run = panel.generate();
    await send('started', {});
    await send('image', { image_url });
    await send('error', { message: '上游生图流在完成前中断' });
    await run;
    assert.match(panel.renderPreview(), /blob:.*中断/s);
    panel.clear();
    assert.equal(panel.preview, '');
    assert.equal(panel.failure, '');
});

test('selected reference images ride the request as data URLs and clear on demand', async () => {
    const { panel, calls, send } = workbench();
    const first = 'data:image/png;base64,AAAA';
    const second = 'data:image/jpeg;base64,BBBB';
    panel.references = [first, second];
    const run = panel.generate();
    assert.deepEqual({ ...calls[0].body }, {
        prompt: 'draw', model: 'draw', endpoint: 'flux', account: 'artist@example.com', effort: 'high', images: [first, second]
    });
    await send('started', {});
    await send('completed', { image_url, request_id: 'abc', endpoint: 'flux', model: 'draw', account: 'artist@example.com', total_cost_usd: 0.25 });
    await run;
    assert.match(panel.render(), /参考图/);
    // 全部移除后请求体不再携带 images 字段。
    panel.references = [];
    panel.prompt = 'draw again';
    const next = panel.generate();
    assert.ok(!('images' in calls[1].body));
    await send('started', {});
    await send('completed', { image_url, request_id: 'abc', endpoint: 'flux', model: 'draw', account: 'artist@example.com', total_cost_usd: 0.25 });
    await next;
});

test('removing one reference keeps the others and the wire order follows the panel order', async () => {
    const { panel, calls, send } = workbench();
    panel.references = ['data:image/png;base64,A', 'data:image/png;base64,B', 'data:image/png;base64,C'];
    panel.removeReference(1);
    assert.deepEqual(panel.references, ['data:image/png;base64,A', 'data:image/png;base64,C']);
    const run = panel.generate();
    assert.deepEqual(calls[0].body.images, ['data:image/png;base64,A', 'data:image/png;base64,C']);
    await send('started', {});
    await send('completed', { image_url, request_id: 'abc', endpoint: 'flux', model: 'draw', account: 'artist@example.com', total_cost_usd: 0.25 });
    await run;
});

test('oversized, non-image or over-count files are rejected before any request', async () => {
    const { panel, calls } = workbench();
    // 从被测源码提取常量,常量改动不会留下莫名失败的测试。
    const limit = eval(source.match(/const MAX_REFERENCE_BYTES = ([^;]+);/)[1]);
    const maxCount = Number(source.match(/const MAX_REFERENCE_COUNT = (\d+);/)[1]);
    await panel.pickReference({ target: { files: [{ type: 'image/png', size: limit + 1 }], value: '' } });
    assert.equal(panel.references.length, 0);
    assert.equal(calls.length, 0);
    await panel.pickReference({ target: { files: [{ type: 'text/plain', size: 10 }], value: '' } });
    assert.equal(panel.references.length, 0);
    assert.equal(calls.length, 0);
    await panel.pickReference({ target: { files: [{ type: 'image/avif', size: 10 }], value: '' } });
    assert.equal(panel.references.length, 0);
    assert.equal(calls.length, 0);
    // 张数上限:已满后再选直接拒绝,已选内容不动(沙箱 Array 不同源,
    // 比较用 JSON 序列化而不是 deepEqual)。
    panel.references = Array.from({ length: maxCount }, (_, at) => `d${at}`);
    assert.match(panel.render(), /<ui-input\s+type="file"[\s\S]*?\?disabled=true/);
    await panel.pickReference({ target: { files: [{ type: 'image/png', size: 10 }], value: '' } });
    assert.equal(JSON.stringify(panel.references), JSON.stringify(Array.from({ length: maxCount }, (_, at) => `d${at}`)));
    assert.equal(calls.length, 0);
});

test('clicking reference or generated image opens the image preview modal', async () => {
    const { panel, send, previews, handlers } = workbench();
    panel.references = ['data:image/png;base64,REF1'];
    const run = panel.generate();
    await send('started', {});
    await send('image', { image_url });
    await send('completed', { image_url, total_cost_usd: 0.1 });
    await run;

    handlers.length = 0;
    const html = panel.render();
    const refClick = Number(html.match(/aria-label="预览参考图 1"[\s\S]*?@click=__fn_(\d+)__/)[1]);
    const previewClick = Number(html.match(/aria-label="放大查看生成的图片"[\s\S]*?@click=__fn_(\d+)__/)[1]);
    handlers[refClick]();
    handlers[previewClick]();
    assert.equal(previews.length, 2);
    assert.equal(previews[0].src, 'data:image/png;base64,REF1');
    assert.equal(previews[1].src, panel.preview);
});

test('pasting images into the prompt textarea appends references without hijacking plain text paste', async () => {
    const { panel, handlers } = workbench();
    const html = panel.render();
    const pasteIdx = Number(html.match(/id="imagegen-prompt"[\s\S]*?@paste=__fn_(\d+)__/)[1]);

    // 纯文本粘贴:不调用 preventDefault,也不新增参考图。
    let textPrevented = false;
    await handlers[pasteIdx]({
        clipboardData: { items: [{ kind: 'string', type: 'text/plain', getAsFile: () => null }] },
        preventDefault() { textPrevented = true; }
    });
    assert.equal(textPrevented, false);
    assert.equal(panel.references.length, 0);

    // 粘贴图片:preventDefault 并进入参考图列表,复用同样的类型/大小校验。
    let imagePrevented = false;
    const pngFile = { type: 'image/png', size: 128, dataUrl: 'data:image/png;base64,PASTED' };
    await handlers[pasteIdx]({
        clipboardData: { items: [{ kind: 'file', type: 'image/png', getAsFile: () => pngFile }] },
        preventDefault() { imagePrevented = true; }
    });
    assert.equal(imagePrevented, true);
    assert.equal(JSON.stringify(panel.references), JSON.stringify(['data:image/png;base64,PASTED']));
});


