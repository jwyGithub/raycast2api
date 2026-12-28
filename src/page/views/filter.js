import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import { message } from '../components.js';

class FilterPanel extends LitElement {
    static properties = {
        request: { attribute: false },
        rules: { state: true },
        busy: { state: true },
        error: { state: true },
        form: { state: true }
    };
    constructor() {
        super();
        this.rules = [];
        this.busy = '';
        this.error = '';
        this.form = null;
    }
    createRenderRoot() {
        return this;
    }
    load() {
        return this.submit('list', {});
    }
    async submit(action, body) {
        if (this.busy) return;
        this.busy = action;
        this.error = '';
        try {
            const rules = await this.request(action, body);
            if (!this.isConnected) return;
            this.rules = rules;
            this.form = null;
        } catch (error) {
            if (!this.isConnected) return;
            this.error = error.message || '操作失败，请重试';
            if (!this.form && this.rules.length) message(this.error);
        } finally {
            this.busy = '';
        }
    }
    edit(rule) {
        this.error = '';
        this.form = rule
            ? { id: rule.id, name: rule.name, match_text: rule.match_text, replace_text: rule.replace_text, enabled: rule.enabled }
            : { name: '', match_text: '', replace_text: '', enabled: true };
    }
    save(event) {
        event.preventDefault();
        if (!this.form.match_text) {
            this.error = '请输入匹配内容';
            return;
        }
        return this.submit(this.form.id ? 'update' : 'create', this.form);
    }
    move(index, offset) {
        const ids = this.rules.map(rule => rule.id);
        const target = index + offset;
        if (target < 0 || target >= ids.length) return;
        [ids[index], ids[target]] = [ids[target], ids[index]];
        return this.submit('reorder', { ids });
    }
    removeRule(rule) {
        if (confirm('确定删除过滤规则「' + (rule.name || '未命名规则') + '」吗？')) {
            return this.submit('delete', { id: rule.id });
        }
    }
    columns() {
        const textColumn = 'max-w-[clamp(12rem,22vw,36rem)]';
        const preview = value =>
            html`<ui-tooltip class="w-full" .content=${value}>
                <code class="whitespace-pre">${value.trim() ? value.replaceAll('\n', '↵ ') : JSON.stringify(value)}</code>
            </ui-tooltip>`;
        const action = 'rounded px-2 py-1.5 hover:bg-slate-100 disabled:opacity-35';
        return [
            { label: '顺序', class: 'tabular-nums text-muted', render: (_, i) => i + 1 },
            {
                label: '规则名称',
                class: 'max-w-44 font-medium',
                render: rule => html`<ui-tooltip class="w-full" .content=${rule.name || '未命名规则'}></ui-tooltip>`
            },
            { label: '匹配内容', class: textColumn, render: rule => preview(rule.match_text) },
            {
                label: '替换内容',
                class: textColumn,
                render: rule => (rule.replace_text ? preview(rule.replace_text) : html`<span class="text-muted">删除匹配内容</span>`)
            },
            {
                label: '状态',
                render: (rule, i) =>
                    html`<button
                        role="switch"
                        aria-checked=${String(rule.enabled)}
                        aria-label=${'启用规则 ' + (rule.name || i + 1)}
                        ?disabled=${!!this.busy}
                        class="flex items-center gap-2 rounded py-1.5 disabled:opacity-50"
                        @click=${() => this.submit('update', { id: rule.id, enabled: !rule.enabled })}
                    >
                        <span
                            class="flex h-5 w-9 items-center rounded-full p-0.5 ${rule.enabled
                                ? 'justify-end bg-emerald-600'
                                : 'bg-slate-300'}"
                        >
                            <span class="size-4 rounded-full bg-white shadow-sm"></span>
                        </span>
                        ${rule.enabled ? '启用' : '禁用'}
                    </button>`
            },
            {
                label: '操作',
                class: 'w-px',
                render: (rule, i) =>
                    html`<div class="-ml-2 flex w-max items-center gap-1">
                        <button
                            class=${action}
                            ?disabled=${!!this.busy || i === 0}
                            aria-label=${'上移第 ' + (i + 1) + ' 条规则'}
                            @click=${() => this.move(i, -1)}
                        >
                            上移
                        </button>
                        <button
                            class=${action}
                            ?disabled=${!!this.busy || i === this.rules.length - 1}
                            aria-label=${'下移第 ' + (i + 1) + ' 条规则'}
                            @click=${() => this.move(i, 1)}
                        >
                            下移
                        </button>
                        <button class=${action} ?disabled=${!!this.busy} @click=${() => this.edit(rule)}>编辑</button>
                        <button class="${action} text-red-600" ?disabled=${!!this.busy} @click=${() => this.removeRule(rule)}>删除</button>
                    </div>`
            }
        ];
    }
    renderEditor() {
        const form = this.form;
        if (!form) return '';
        const field = 'mt-2 block w-full rounded-lg border border-line px-3 py-2 text-sm';
        const close = () => {
            this.form = null;
            this.error = '';
        };
        return html`<ui-dialog
            .open=${true}
            size="xl"
            .heading=${form.id ? '编辑过滤规则' : '新增过滤规则'}
            .dismissible=${!this.busy}
            @dialog-close=${close}
            .content=${html`<form id="filter-form" @submit=${event => this.save(event)}>
                <fieldset class="grid min-w-0 gap-4 text-xs" ?disabled=${!!this.busy}>
                    <label
                        >规则名称<input class=${field} placeholder="选填" .value=${form.name} @input=${e => (form.name = e.target.value)}
                    /></label>
                    <label
                        >匹配内容 <span class="text-muted">（必填，区分大小写）</span>
                        <textarea
                            required
                            autofocus
                            rows="5"
                            spellcheck="false"
                            class="${field} font-mono"
                            .value=${form.match_text}
                            @input=${e => (form.match_text = e.target.value)}
                        ></textarea>
                    </label>
                    <label
                        >替换内容 <span class="text-muted">（留空将删除匹配内容）</span>
                        <textarea
                            rows="5"
                            spellcheck="false"
                            class="${field} font-mono"
                            .value=${form.replace_text}
                            @input=${e => (form.replace_text = e.target.value)}
                        ></textarea>
                    </label>
                    <label class="flex items-center gap-2"
                        ><input type="checkbox" .checked=${form.enabled} @change=${e => (form.enabled = e.target.checked)} />启用规则</label
                    >
                </fieldset>
                ${this.error ? html`<p role="alert" class="mt-3 text-xs text-red-600">${this.error}</p>` : ''}
            </form>`}
            .footer=${html`<ui-button label="取消" .disabled=${!!this.busy} @button-click=${close}></ui-button>
                <button
                    type="submit"
                    form="filter-form"
                    ?disabled=${!!this.busy}
                    class="rounded-lg bg-brand px-4 text-[13px] font-medium text-white disabled:opacity-50"
                >
                    ${this.busy ? '保存中…' : '保存'}
                </button>`}
        ></ui-dialog>`;
    }
    render() {
        return html`<section class="flex h-full min-h-0 flex-col p-4" aria-label="内容过滤">
                <div class="mb-4 flex shrink-0 flex-wrap items-center justify-between gap-3">
                    <div class="text-xs leading-5 text-muted">
                        <p class="font-medium text-ink">
                            已启用 ${this.rules.filter(rule => rule.enabled).length} / ${this.rules.length} 条规则
                        </p>
                        <p>发送前按顺序替换附加系统指令和消息正文，区分大小写，保留空格和换行。</p>
                    </div>
                    <div class="flex gap-2">
                        <ui-button label="刷新列表" .disabled=${!!this.busy} @button-click=${() => this.load()}></ui-button>
                        <ui-button
                            label="新增规则"
                            variant="primary"
                            .disabled=${!!this.busy}
                            @button-click=${() => this.edit()}
                        ></ui-button>
                    </div>
                </div>
                <ui-table
                    class="min-h-0 flex-1"
                    caption="内容过滤规则"
                    .columns=${this.columns()}
                    .rows=${this.rules}
                    .loading=${!!this.busy}
                    .empty=${this.busy === 'list' ? '加载中…' : this.error || '暂无内容过滤规则，点击「新增规则」开始配置。'}
                ></ui-table>
            </section>
            ${this.renderEditor()}`;
    }
}
customElements.define('filter-panel', FilterPanel);

