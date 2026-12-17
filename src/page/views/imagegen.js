import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import { message, previewImage, closeImagePreview } from '../components.js';

const endpointLabels = {
    gpt_image: 'gpt_image（GPT Image 2.6）',
    dalle: 'dalle（DALL·E 3）',
    stable_diffusion: 'stable_diffusion（SD 3.5 Large）',
    nano_banana: 'nano_banana',
    flux: 'flux',
    'flux-kontext': 'flux-kontext（图像编辑）',
    nano_banana_lite: 'nano_banana_lite'
};

// 图生图参考图:base64 后随请求体走 JSON,工作台路由不设请求体上限,
// 前端按单张 5 MB × 最多 10 张约束;超限的文件提示用户裁剪/压缩后再传。
const MAX_REFERENCE_BYTES = 5 * 1024 * 1024;
const MAX_REFERENCE_COUNT = 10;
const ACCEPTED_REFERENCE_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif'];

const stages = {
    submitting: '正在提交请求',
    waiting: '等待模型响应',
    preparing: '正在准备生图',
    generating: '正在生成图片',
    downloading: '正在下载图片',
    loading: '正在加载预览',
    finalizing: '图片已就绪，等待费用信息'
};

function duration(seconds) {
    return [Math.floor(seconds / 60), seconds % 60].map(n => String(n).padStart(2, '0')).join(':');
}

// A network chunk may end in the middle of a UTF-8 character, a line or a CRLF pair.
async function* generationEvents(body) {
    if (!body) throw new Error('生图响应没有事件流。');
    const reader = body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';
    let event = '';
    let data = [];
    let ended = false;
    try {
        while (!ended) {
            const { value, done } = await reader.read();
            ended = done;
            buffer += done ? decoder.decode() : decoder.decode(value, { stream: true });
            const endings = /\r\n|\r|\n/g;
            let start = 0;
            for (let end; (end = endings.exec(buffer)); ) {
                if (!done && end[0] === '\r' && endings.lastIndex === buffer.length) break;
                const line = buffer.slice(start, end.index);
                start = endings.lastIndex;
                if (line === '') {
                    if (data.length) yield { event: event || 'message', payload: JSON.parse(data.join('\n')) };
                    event = '';
                    data = [];
                } else {
                    const colon = line.indexOf(':');
                    const name = colon < 0 ? line : line.slice(0, colon);
                    const field = colon < 0 ? '' : line.slice(colon + 1).replace(/^ /, '');
                    if (name === 'event') event = field;
                    if (name === 'data') data.push(field);
                }
            }
            buffer = buffer.slice(start);
        }
    } finally {
        if (!ended) await reader.cancel().catch(() => {});
        reader.releaseLock();
    }
}

class ImageGenPanel extends LitElement {
    static properties = {
        request: { attribute: false },
        endpoints: { state: true },
        models: { state: true },
        accounts: { state: true },
        endpoint: { state: true },
        model: { state: true },
        effort: { state: true },
        account: { state: true },
        prompt: { state: true },
        references: { state: true },
        generating: { state: true },
        stage: { state: true },
        elapsed: { state: true },
        result: { state: true },
        preview: { state: true },
        failure: { state: true }
    };
    constructor() {
        super();
        this.durations = new Map();
        Object.assign(this, {
            endpoints: [],
            models: [],
            accounts: [],
            endpoint: 'gpt_image',
            model: '',
            effort: '',
            account: '',
            prompt: '',
            references: [],
            generating: false,
            stage: '',
            elapsed: 0,
            result: null,
            preview: '',
            failure: ''
        });
    }
    createRenderRoot() {
        return this;
    }
    async load() {
        try {
            const data = await this.request('endpoints', {});
            this.endpoints = data.endpoints || [];
            this.models = data.models || [];
            this.accounts = data.accounts || [];
            if (!this.endpoint && this.endpoints.length) this.endpoint = this.endpoints[0];
            // 恢复上次选择的模型/账号仍有效则保留,否则落到第一个。
            if (!this.models.some(m => m.id === this.model)) this.model = this.models[0]?.id || '';
            if (this.account && !this.accounts.some(a => a.email === this.account)) this.account = '';
            // 推理强度随模型走:恢复的选择仍有效则保留,否则落目录默认。
            const efforts = this.currentEfforts();
            if (!efforts.includes(this.effort)) this.effort = this.currentDefault() || '';
        } catch (error) {
            message(error.message || '加载生图端点失败');
        }
    }
    /** 当前所选模型的推理强度选项;不支持推理的模型为空表。 */
    currentEfforts() {
        return this.models.find(m => m.id === this.model)?.efforts || [];
    }
    /** 当前所选模型的目录默认强度(不支持推理时为空串)。 */
    currentDefault() {
        return this.models.find(m => m.id === this.model)?.default || '';
    }
    /** 切换模型:推理强度选项实时更新,选中的值失效则落目录默认。 */
    changeModel(model) {
        this.model = model;
        const efforts = this.currentEfforts();
        if (!efforts.includes(this.effort)) this.effort = this.currentDefault() || '';
    }
    accountLabel(email) {
        const found = this.accounts.find(a => a.email === email);
        if (!found) return email;
        return found.proxy === 'direct' ? email : `${email}（${found.proxy}）`;
    }
    /** 选择参考图(可多选):逐个读为 data URL;单文件超限或张数超限
        直接拒绝新图,已选的保持不动。 */
    async pickReference(event) {
        const files = [...(event.target.files || [])];
        event.target.value = '';
        await this.addReferences(files);
    }
    /** 提示词区域粘贴图片(Ctrl/Cmd+V):复用 addReferences 校验与读取;
        纯文本粘贴不拦截,保持默认输入行为。 */
    async pasteReference(event) {
        const items = [...(event.clipboardData?.items || [])];
        const files = items
            .filter(item => item.kind === 'file' && item.type.startsWith('image/'))
            .map(item => item.getAsFile())
            .filter(Boolean);
        if (!files.length) return;
        event.preventDefault();
        await this.addReferences(files);
    }
    async addReferences(files) {
        if (!files.length || this.generating) return;
        for (const file of files) {
            if (!ACCEPTED_REFERENCE_TYPES.includes(file.type)) {
                message('仅支持 PNG、JPEG、WebP、GIF 格式的参考图。');
                continue;
            }
            if (file.size > MAX_REFERENCE_BYTES) {
                message(`参考图不能超过 ${(MAX_REFERENCE_BYTES / 1024 / 1024).toFixed(1)} MB，请先压缩。`);
                continue;
            }
            if (this.references.length >= MAX_REFERENCE_COUNT) {
                message(`最多 ${MAX_REFERENCE_COUNT} 张参考图。`);
                break;
            }
            const reader = new FileReader();
            const dataUrl = await new Promise((resolve, reject) => {
                reader.onload = () => resolve(reader.result);
                reader.onerror = () => reject(new Error('读取图片失败。'));
                reader.readAsDataURL(file);
            }).catch(error => {
                message(error.message || '读取图片失败。');
                return '';
            });
            if (!dataUrl || this.generating) continue;
            if (this.references.length >= MAX_REFERENCE_COUNT) {
                message(`最多 ${MAX_REFERENCE_COUNT} 张参考图。`);
                break;
            }
            this.references = [...this.references, dataUrl];
        }
    }
    removeReference(index) {
        this.references = this.references.filter((_, at) => at !== index);
    }
    stop() {
        clearInterval(this.timer);
        if (this.generating) this.elapsed = Math.floor((performance.now() - this.startTime) / 1000);
        this.controller = null;
        this.generating = false;
    }
    cancel() {
        this.controller?.abort();
        this.stop();
        this.stage = 'cancelled';
    }
    clear() {
        this.controller?.abort();
        this.stop();
        closeImagePreview();
        if (this.preview) URL.revokeObjectURL(this.preview);
        this.preview = '';
        this.result = null;
        this.failure = '';
        this.stage = '';
        this.elapsed = 0;
        this.lastPing = null;
    }
    disconnectedCallback() {
        super.disconnectedCallback();
        this.clear();
    }
    async generate() {
        if (this.generating) return;
        if (!this.prompt.trim()) {
            message('请输入生图提示词。');
            return;
        }
        this.clear();
        const controller = this.controller = new AbortController();
        const { signal } = controller;
        const timingKey = JSON.stringify([this.endpoint, this.model, this.effort]);
        this.previousDuration = this.durations.get(timingKey);
        this.generating = true;
        this.stage = 'submitting';
        this.startTime = performance.now();
        this.timer = setInterval(() => {
            this.elapsed = Math.floor((performance.now() - this.startTime) / 1000);
        }, 1000);
        try {
            const response = await this.request('workbench/generations', {
                endpoint: this.endpoint,
                prompt: this.prompt.trim(),
                ...(this.references.length ? { images: this.references } : {}),
                ...(this.model ? { model: this.model } : {}),
                ...(this.effort ? { effort: this.effort } : {}),
                ...(this.account ? { account: this.account } : {})
            }, { accept: 'text/event-stream', signal });
            for await (const { event, payload } of generationEvents(response.body)) {
                if (signal.aborted) return;
                if (event === 'error') throw new Error(payload.message || '生成失败');
                if (event === 'started') {
                    this.result = payload;
                    this.stage = 'waiting';
                } else if (event === 'progress') {
                    if (payload.stage === 'ping') {
                        this.lastPing = this.elapsed;
                    } else if (Object.hasOwn(stages, payload.stage)) {
                        this.stage = payload.stage;
                        if (this.stage === 'waiting') this.lastPing = null;
                        this.result = { ...this.result, ...payload };
                    }
                } else if (event === 'image') {
                    this.stage = 'loading';
                    if (!/^\/v1\/vision\/images\/[0-9a-f]{32}$/.test(payload.image_url)) throw new Error('工作台返回了无效的图片地址。');
                    const blob = await this.request(payload.image_url, undefined, { accept: 'image/*', method: 'GET', signal });
                    if (signal.aborted) return;
                    const previous = this.preview;
                    this.preview = URL.createObjectURL(blob);
                    this.stage = 'finalizing';
                    if (previous) URL.revokeObjectURL(previous);
                    this.result = { ...this.result, ...payload };
                } else if (event === 'completed') {
                    if (!this.preview || this.result.image_url !== payload.image_url) throw new Error('生成结束，但没有收到对应的图片。');
                    this.result = { ...this.result, ...payload };
                    this.stage = 'completed';
                    message('生成成功', 'success');
                    return;
                }
            }
            throw new Error('生图连接在完成前中断。');
        } catch (error) {
            if (!signal.aborted) {
                this.failure = error.message || '生成失败';
                this.stage = 'failed';
                message('生图失败，请查看图片预览区。');
            }
        } finally {
            if (this.controller === controller) {
                this.stop();
                if (this.stage === 'completed' && this.elapsed && !(this.result.attempt > 1)) {
                    this.durations.set(timingKey, this.elapsed);
                }
            }
        }
    }
    usd(value) {
        if (value == null) return '—';
        return '$' + value.toFixed(5);
    }
    render() {
        const busy = this.generating;
        return html`<div class="h-full min-h-0 overflow-auto p-4">
            <div class="grid h-full grid-cols-[22rem_minmax(0,1fr)] gap-4 max-[700px]:h-auto max-[700px]:grid-cols-1">
                <section aria-label="生图条件" class="flex min-w-0 flex-col gap-4 rounded-lg border border-line bg-white p-4">
                    <div class="grid gap-1.5">
                        <span class="text-xs text-muted">账号</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="账号"
                            .options=${this.accounts.map(({ email }) => [email, email])}
                            .value=${this.account}
                            .disabled=${busy}
                            @select-change=${e => (this.account = e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid gap-1.5">
                        <span class="text-xs text-muted">模型</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="模型"
                            .options=${this.models.map(m => [m.id, m.id])}
                            .value=${this.model}
                            .disabled=${busy}
                            @select-change=${e => this.changeModel(e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid gap-1.5">
                        <span class="text-xs text-muted">推理强度</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label=${this.currentEfforts().length ? '推理强度' : '不支持推理'}
                            .options=${this.currentEfforts().map(e => [e, e])}
                            .value=${this.effort}
                            .disabled=${busy || !this.currentEfforts().length}
                            @select-change=${e => (this.effort = e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid gap-1.5">
                        <span class="text-xs text-muted">生图端点</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="生图端点"
                            .options=${this.endpoints.map(e => [e, endpointLabels[e] || e])}
                            .value=${this.endpoint}
                            .disabled=${busy}
                            @select-change=${e => (this.endpoint = e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid gap-1.5">
                        <span class="text-xs text-muted">参考图（可选，图生图，最多 ${MAX_REFERENCE_COUNT} 张）</span>
                        <div class="flex flex-wrap items-center gap-2">
                            <label
                                class="h-9 shrink-0 cursor-pointer rounded-lg border border-line px-3 text-[13px] leading-9 select-none ${busy || this.references.length >= MAX_REFERENCE_COUNT ? 'pointer-events-none opacity-40' : ''}"
                            >
                                ${this.references.length ? '再加一张' : '选择图片'}
                                <input
                                    type="file"
                                    accept=${ACCEPTED_REFERENCE_TYPES.join(',')}
                                    multiple
                                    class="hidden"
                                    ?disabled=${busy || this.references.length >= MAX_REFERENCE_COUNT}
                                    @change=${e => this.pickReference(e)}
                                />
                            </label>
                            ${this.references.map((src, index) => html`<span class="relative shrink-0">
                                <button
                                    type="button"
                                    class="block h-9 w-9 cursor-zoom-in overflow-hidden rounded border border-line transition-opacity hover:opacity-85"
                                    aria-label="预览参考图 ${index + 1}"
                                    title="点击预览参考图 ${index + 1}"
                                    @click=${() => previewImage(src, { title: `参考图 ${index + 1}`, alt: `参考图 ${index + 1}` })}
                                >
                                    <img
                                        src=${src}
                                        alt="参考图 ${index + 1}"
                                        class="h-full w-full object-cover"
                                    />
                                </button>
                                <button
                                    type="button"
                                    aria-label="移除参考图 ${index + 1}"
                                    class="absolute -right-1.5 -top-1.5 grid size-4 place-items-center rounded-full bg-slate-600 text-[10px] leading-none text-white ${busy ? 'pointer-events-none opacity-40' : ''}"
                                    ?disabled=${busy}
                                    @click=${() => this.removeReference(index)}
                                >×</button>
                            </span>`)}
                        </div>
                    </div>
                    <div class="flex flex-1 flex-col gap-1.5">
                        <label for="imagegen-prompt" class="text-xs text-muted">生图提示词</label>
                        <textarea
                            id="imagegen-prompt"
                            class="min-h-28 w-full flex-1 resize-none rounded-lg border border-line bg-white px-3 py-2 text-[13px] leading-5"
                            placeholder=${this.references.length ? '描述要如何改编参考图…（支持粘贴图片）' : '描述要生成的图片…（支持 Ctrl/Cmd+V 粘贴参考图）'}
                            .value=${this.prompt}
                            ?disabled=${busy}
                            @input=${e => (this.prompt = e.target.value)}
                            @paste=${e => this.pasteReference(e)}
                        ></textarea>
                    </div>
                    <button
                        type="button"
                        class="h-9 shrink-0 rounded-lg px-5 text-[13px] text-white disabled:opacity-40 ${busy ? 'bg-red-600 hover:bg-red-700' : 'bg-brand'}"
                        @click=${busy ? this.cancel : this.generate}
                    >
                        ${busy ? '停止' : '生成图片'}
                    </button>
                </section>

                ${this.renderPreview()}
            </div>
        </div>`;
    }
    renderPreview() {
        const result = this.result;
        const cancelled = this.stage === 'cancelled';
        const details = [result?.size?.replace('x', ' × '), result?.count && `${result.count} 张`];
        const waiting = ['waiting', 'preparing', 'generating'].includes(this.stage);
        if (waiting && this.lastPing != null) {
            const age = this.elapsed - this.lastPing;
            details.push(age < 2 ? '刚刚收到上游心跳' : `上游心跳 ${age} 秒前`);
        }
        return html`<section aria-labelledby="imagegen-preview" class="flex min-w-0 flex-col rounded-lg border border-line bg-white p-4">
            <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
                <h2 id="imagegen-preview" class="font-semibold">图片预览</h2>
                ${this.stage ? html`<span class="text-muted tabular-nums" role="timer">
                    ${this.generating ? '已等待' : '用时'} ${duration(this.elapsed)}
                </span>` : ''}
            </div>
            ${result
                ? html`
                      <dl
                          aria-label="生成信息"
                          tabindex="0"
                          class="mt-3 flex shrink-0 gap-4 overflow-x-auto text-xs leading-5 whitespace-nowrap"
                      >
                          ${[
                              ['端点', endpointLabels[result.endpoint] || result.endpoint],
                              ['模型', result.model],
                              ['账号', this.accountLabel(result.account || '')],
                              ['请求 ID', result.request_id],
                              ['本地花费', this.usd(result.total_cost_usd)]
                          ].map(
                              ([label, value]) =>
                                  html`<div class="flex shrink-0 items-baseline gap-1.5">
                                      <dt class="text-muted">${label}</dt>
                                      <dd class="font-mono">${value}</dd>
                                  </div>`
                          )}
                      </dl>
                  `
                : ''}
            <div class="relative mt-3 grid min-h-64 flex-1 place-items-center rounded-lg border border-line bg-slate-50">
                ${this.preview
                    ? html`<button
                          type="button"
                          class="absolute inset-0 flex h-full w-full cursor-zoom-in items-center justify-center p-3"
                          aria-label="放大查看生成的图片"
                          title="点击查看大图"
                          @click=${() => previewImage(this.preview, { title: '生成结果预览', alt: '生成的图片' })}
                      >
                          <img src=${this.preview} alt="生成的图片" class="max-h-full max-w-full rounded object-contain" />
                      </button>`
                    : ''}
                ${this.generating && !this.preview ? html`<div class="grid justify-items-center gap-3 p-4 text-center">
                    <span aria-hidden="true" class="size-7 animate-spin rounded-full border-2 border-line border-t-brand"></span>
                    <p role="status" class="text-sm font-medium">
                        ${result?.attempt > 1 ? `第 ${result.attempt} 次尝试 · ` : ''}${stages[this.stage]}
                    </p>
                    ${details.some(Boolean) ? html`<p class="text-xs text-muted tabular-nums">${details.filter(Boolean).join(' · ')}</p>` : ''}
                    ${this.previousDuration ? html`<p class="text-xs text-muted tabular-nums">上次同配置用时 ${duration(this.previousDuration)}</p>` : ''}
                </div>` : ''}
                ${!this.stage ? html`<p class="text-xs text-muted">生成的图片会显示在这里</p>` : ''}
                ${!this.preview && (this.failure || cancelled) ? this.renderNotice() : ''}
            </div>
            ${this.preview && (this.generating || this.failure || cancelled) ? this.renderNotice() : ''}
        </section>`;
    }
    renderNotice() {
        return html`<p role=${this.failure ? 'alert' : 'status'} class="max-w-full p-3 text-[13px] leading-5 whitespace-pre-wrap text-muted [overflow-wrap:anywhere]">${
            this.failure || (this.stage === 'cancelled' ? '已停止等待，上游可能仍会完成生成并计费。' : stages[this.stage])
        }</p>`;
    }
}
customElements.define('imagegen-panel', ImageGenPanel);

