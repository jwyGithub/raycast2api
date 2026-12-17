const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const source = readFileSync(join(__dirname, '../src/page/views/vision.js'), 'utf8');

function mountVision() {
    let Panel;
    const revoked = [];
    const previews = [];
    let closedPreviews = 0;
    let seq = 0;
    const handlers = [];
    runInNewContext(source.replace(/^import .*;\r?\n/gm, ''), {
        LitElement: class {},
        customElements: { define: (_, component) => { Panel = component; } },
        formatDate: v => String(v),
        message() {},
        previewImage(src, options) { previews.push({ src, options }); },
        closeImagePreview() { closedPreviews++; },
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
        URL: {
            createObjectURL: () => `blob:ref-${++seq}`,
            revokeObjectURL: url => revoked.push(url)
        }
    });
    const panel = new Panel();
    return { panel, revoked, previews, handlers, getClosedPreviews: () => closedPreviews };
}

test('generation detail loads reference image previews via authenticated GET, previews on click, and revokes on close', async () => {
    const { panel, revoked, previews, handlers, getClosedPreviews } = mountVision();
    const calls = [];
    const genHash = 'a'.repeat(32);
    const refHash1 = 'b'.repeat(32);
    const refHash2 = 'c'.repeat(32);
    panel.request = async (path, body, options) => {
        calls.push({ path, body, options });
        if (path === 'detail') {
            return {
                id: 1,
                request_id: 'req-1',
                created_at: 1700000000,
                account_email: 'artist@example.com',
                requested_model: 'draw',
                upstream_model: 'draw',
                kind: 'generation',
                arguments: JSON.stringify({ prompt: 'edit', reference_images: [refHash1, refHash2] }),
                media_type: 'image/png',
                image_size: 123,
                content_hash: genHash,
                cache_hit: false,
                image_data_url: 'data:image/png;base64,AAAA',
                reference_images: [
                    { content_hash: refHash1, media_type: 'image/png', image_size: 100 },
                    { content_hash: refHash2, media_type: 'image/jpeg', image_size: 200 }
                ]
            };
        }
        return new Blob(['img']);
    };

    await panel.openDetail(genHash);
    // 等待并发加载参考图缩略图完成。
    await new Promise(resolve => setImmediate(resolve));

    const imageCalls = calls.filter(c => c.options?.method === 'GET');
    assert.deepEqual(
        imageCalls.map(c => ({ path: c.path, accept: c.options.accept })),
        [
            { path: `/v1/vision/images/${refHash1}`, accept: 'image/*' },
            { path: `/v1/vision/images/${refHash2}`, accept: 'image/*' }
        ]
    );
    handlers.length = 0;
    const rendered = panel.renderDetailContent();
    assert.match(rendered, /参考图（2 张）/);
    assert.match(rendered, /blob:ref-1/);
    assert.match(rendered, /blob:ref-2/);

    // 点击主图与参考图打开图片预览弹窗，不跳转加载其他详情。
    const detailCallsBefore = calls.filter(c => c.path === 'detail').length;
    const mainClick = Number(rendered.match(/aria-label="放大查看图片"[\s\S]*?@click=__fn_(\d+)__/)[1]);
    const refClick = Number(rendered.match(/title=点击预览 参考图 1（100 B）[\s\S]*?@click=__fn_(\d+)__/)[1]);
    handlers[mainClick]();
    handlers[refClick]();
    assert.equal(calls.filter(c => c.path === 'detail').length, detailCallsBefore);
    assert.deepEqual(previews.map(p => p.src), ['data:image/png;base64,AAAA', 'blob:ref-1']);

    panel.closeDetail();
    assert.equal(getClosedPreviews(), 1);
    assert.deepEqual(revoked.sort(), ['blob:ref-1', 'blob:ref-2']);
});
