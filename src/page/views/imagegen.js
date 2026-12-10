import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import { message } from '../components.js';

const endpointLabels = {
    gpt_image: 'gpt_image（GPT Image 2.6）',
    dalle: 'dalle（DALL·E 3）',
    stable_diffusion: 'stable_diffusion（SD 3.5 Large）',
    nano_banana: 'nano_banana',
    flux: 'flux',
    nano_banana_lite: 'nano_banana_lite'
};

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
        generating: { state: true },
        result: { state: true },
        error: { state: true },
        history: { state: true }
    };
    constructor() {
        super();
        Object.assign(this, {
            endpoints: [],
            models: [],
            accounts: [],
            endpoint: 'gpt_image',
            model: '',
            effort: '',
            account: '',
            prompt: '',
            generating: false,
            result: null,
            error: '',
            history: []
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
    async generate() {
        if (this.generating) return;
        if (!this.prompt.trim()) {
            message('请输入生图提示词。');
            return;
        }
        this.generating = true;
        this.error = '';
        try {
            const result = await this.request('run', {
                endpoint: this.endpoint,
                prompt: this.prompt.trim(),
                ...(this.model ? { model: this.model } : {}),
                ...(this.effort ? { effort: this.effort } : {}),
                ...(this.account ? { account: this.account } : {})
            });
            this.result = result;
            // 本地历史(仅当前页面会话;持久记录在 Vision 管理)。
            this.history = [
                {
                    request_id: result.request_id,
                    endpoint: result.endpoint,
                    model: result.model,
                    account: result.account,
                    cost: result.total_cost_usd,
                    image_data_url: result.image_data_url
                },
                ...this.history
            ].slice(0, 12);
            message('生成成功', 'success');
        } catch (error) {
            this.error = error.message || '生成失败';
            message(this.error);
        } finally {
            this.generating = false;
        }
    }
    usd(value) {
        if (value == null) return '—';
        return '$' + value.toFixed(5);
    }
    render() {
        const busy = this.generating;
        return html`<div class="mx-auto flex h-full min-h-0 w-full flex-col gap-4 overflow-auto px-4 pt-4 max-[700px]:px-5">
            <section class="shrink-0 rounded-lg border bg-white p-4">
                <div class="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_minmax(0,.8fr)_minmax(0,1fr)] gap-3 max-[900px]:grid-cols-2 max-[700px]:grid-cols-1">
                    <div class="grid grid-cols-[4.5rem_minmax(0,1fr)] items-center gap-2">
                        <span class="whitespace-nowrap text-xs text-muted">生图端点</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="生图端点"
                            .options=${this.endpoints.map(e => [e, endpointLabels[e] || e])}
                            .value=${this.endpoint}
                            .disabled=${busy}
                            @select-change=${e => (this.endpoint = e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid grid-cols-[4.5rem_minmax(0,1fr)] items-center gap-2">
                        <span class="whitespace-nowrap text-xs text-muted">模型</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="模型"
                            .options=${this.models.map(m => [m.id, m.id])}
                            .value=${this.model}
                            .disabled=${busy}
                            @select-change=${e => this.changeModel(e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid grid-cols-[4.5rem_minmax(0,1fr)] items-center gap-2">
                        <span class="whitespace-nowrap text-xs text-muted">推理强度</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label=${this.currentEfforts().length ? '推理强度' : '不支持推理'}
                            .options=${this.currentEfforts().map(e => [e, e])}
                            .value=${this.effort}
                            .disabled=${busy || !this.currentEfforts().length}
                            @select-change=${e => (this.effort = e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid grid-cols-[4.5rem_minmax(0,1fr)] items-center gap-2">
                        <span class="whitespace-nowrap text-xs text-muted">账号</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="账号"
                            .options=${this.accounts.map(a => [a.email, this.accountLabel(a.email)])}
                            .value=${this.account}
                            .disabled=${busy}
                            @select-change=${e => (this.account = e.detail.value)}
                        ></ui-select>
                    </div>
                </div>
                <label for="imagegen-prompt" class="mt-3 block text-xs text-muted">生图提示词</label>
                <textarea
                    id="imagegen-prompt"
                    class="mt-1.5 min-h-28 w-full rounded-lg border border-line bg-white px-3 py-2 text-[13px] leading-5"
                    placeholder="描述要生成的图片…"
                    .value=${this.prompt}
                    ?disabled=${busy}
                    @input=${e => (this.prompt = e.target.value)}
                ></textarea>
                <div class="mt-3 flex items-center gap-3">
                    <button
                        class="h-9 rounded-lg bg-brand px-5 text-[13px] text-white disabled:opacity-40"
                        ?disabled=${busy}
                        @click=${this.generate}
                    >
                        ${busy ? '生成中…' : '生成图片'}
                    </button>
                    <span class="text-xs text-muted">请求与图片下载都走所选账号的路由（代理/直连）；消耗账号 credits,结果同时记录到 Vision 管理</span>
                </div>
                ${this.error ? html`<p class="mt-2 text-xs text-red-600" role="alert">${this.error}</p>` : ''}
            </section>

            ${this.result ? this.renderResult() : ''}
            ${this.history.length ? this.renderHistory() : ''}
        </div>`;
    }
    renderResult() {
        const r = this.result;
        return html`<section class="shrink-0 rounded-lg border bg-white p-4">
            <h2 class="text-xs font-semibold">本次结果</h2>
            <div class="mt-3 grid grid-cols-[minmax(0,2fr)_minmax(0,1fr)] gap-4 max-[700px]:grid-cols-1">
                <div class="grid min-h-64 place-items-center rounded-lg border bg-slate-50 p-3">
                    <img src=${r.image_data_url} alt="generated" class="max-h-96 max-w-full rounded object-contain" />
                </div>
                <dl class="grid content-start gap-x-4 gap-y-1 text-xs leading-5">
                    ${[
                        ['端点', endpointLabels[r.endpoint] || r.endpoint],
                        ['模型', r.model],
                        ['账号', this.accountLabel(r.account || '')],
                        ['请求 ID', r.request_id],
                        ['本地花费', this.usd(r.total_cost_usd)]
                    ].map(([label, value]) => html`<div class="flex min-w-0 items-baseline gap-1.5">
                        <dt class="shrink-0 text-muted">${label}</dt>
                        <dd class="min-w-0 flex-1 truncate font-mono" title=${value}>${value}</dd>
                    </div>`)}
                </dl>
            </div>
        </section>`;
    }
    renderHistory() {
        return html`<section class="shrink-0 rounded-lg border bg-white p-4">
            <h2 class="text-xs font-semibold">本次会话历史（持久记录见 Vision 管理）</h2>
            <div class="mt-3 flex flex-wrap gap-3">
                ${this.history.map(h => html`<div class="w-40 overflow-hidden rounded-lg border">
                    <img src=${h.image_data_url} alt="generated" class="h-32 w-full object-cover" />
                    <div class="px-2 py-1.5 text-[11px] leading-4 text-muted">
                        <div class="truncate font-mono" title=${h.endpoint}>${h.endpoint}</div>
                        <div class="tabular-nums">${this.usd(h.cost)}</div>
                    </div>
                </div>`)}
            </div>
        </section>`;
    }
}
customElements.define('imagegen-panel', ImageGenPanel);
