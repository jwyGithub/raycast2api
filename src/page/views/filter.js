import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import { message } from '../components.js';
import { filterHitList, filterScopes, hitTotal, matchModes } from '../components/filter-hits.js';

const scopeHints = {
    tool_description: '仅替换本地工具的描述，保留自定义工具末尾的输入语法。',
    tool_parameters: '仅替换本地工具参数 JSON Schema 中的 description 文本。',
    tool_arguments: '仅替换历史调用参数中的 JSON 字符串值，路径和命令也可能被改写。',
    tool_name: '本地工具名须唯一。发送时同步更新工具引用，返回时还原名称。名称冲突在实际请求中检查。'
};

const regexExamples = [
    {
        label: '忽略大小写', match_text: '(?i)Claude Code', replace_text: 'Raycast Agent',
        hint: '(?i) 让后面的文字匹配时忽略大小写。', effect: 'CLAUDE CODE → Raycast Agent'
    },
    {
        label: '匹配空白', match_text: String.raw`You\s+are\s+Claude\s+Code`, replace_text: 'You are Raycast Agent',
        hint: String.raw`\s+ 匹配一个或多个空格、制表符或换行。`, effect: 'You   are Claude   Code → You are Raycast Agent'
    },
    {
        label: '保留版本号', match_text: String.raw`Claude Code v(\d+)`, replace_text: 'Raycast Agent v$1',
        hint: String.raw`(\d+) 捕获连续数字，替换时用 $1 引用这组数字。`, effect: 'Claude Code v12 → Raycast Agent v12'
    },
    {
        label: '删除整行', match_text: String.raw`(?m)^Debug:[^\r\n]*\r?\n?`, replace_text: '',
        hint: '开启 (?m) 后，^ 匹配每行开头。这里匹配以 Debug: 开头的整行及行尾换行。',
        effect: '替换内容留空，删除「Debug: on」所在的整行。'
    }
];

class FilterPanel extends LitElement {
    static properties = {
        request: { attribute: false },
        rules: { state: true },
        busy: { state: true },
        error: { state: true },
        form: { state: true },
        preview: { state: true }
    };
    constructor() {
        super();
        this.rules = [];
        this.busy = '';
        this.error = '';
        this.form = null;
        this.preview = null;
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
            const data = await this.request(action, body);
            if (!this.isConnected) return;
            if (action === 'preview') {
                this.preview = { ...body, result: data };
                return;
            }
            if (action === 'export') {
                const link = document.createElement('a');
                link.download = 'filter-rules.json';
                link.href = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }));
                try {
                    link.click();
                } finally {
                    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
                }
                return;
            }
            this.rules = data;
            this.form = null;
            if (action === 'import') message('已追加 ' + body.rules.length + ' 条规则', 'success');
        } catch (error) {
            if (!this.isConnected) return;
            this.error = error.message || '操作失败，请重试';
            if (!this.form && !this.preview && this.rules.length) message(this.error);
        } finally {
            this.busy = '';
        }
    }
    async importRules(input) {
        const file = input.files[0];
        input.value = '';
        if (!file || this.busy) return;
        let data;
        try {
            data = JSON.parse(await file.text());
        } catch {
            if (this.isConnected) message('无法读取文件，请选择有效的 JSON 规则文件');
            return;
        }
        if (!this.isConnected || this.busy) return;
        if (!Array.isArray(data?.rules) || !data.rules.length) {
            message('文件中没有可导入的规则');
            return;
        }
        const enabled = data.rules.filter(rule => rule?.enabled !== false).length;
        if (confirm(`将按顺序追加 ${data.rules.length} 条规则，其中 ${enabled} 条会立即启用。确认导入？`)) {
            return this.submit('import', data);
        }
    }
    edit(rule) {
        this.error = '';
        if (rule) {
            const { id, name, match_text, replace_text, match_mode, scopes, enabled } = rule;
            this.form = { id, name, match_text, replace_text, match_mode, scopes, enabled };
        } else {
            this.form = { name: '', match_text: '', replace_text: '', match_mode: 'literal', scopes: ['instructions'], enabled: true };
        }
    }
    insertExample({ match_text, replace_text }) {
        const form = this.form;
        if (form.match_text === match_text && form.replace_text === replace_text) return;
        if ((form.match_text || form.replace_text) && !confirm('插入示例会覆盖当前的匹配内容和替换内容，是否继续？')) return;
        this.error = '';
        this.form = { ...form, match_text, replace_text };
    }
    save(event) {
        event.preventDefault();
        if (!this.form.match_text) {
            this.error = '请输入匹配内容';
            return;
        }
        if (!this.form.scopes.length) {
            this.error = '请至少选择一个作用范围';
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
        const textColumn = 'max-w-[clamp(10rem,18vw,36rem)]';
        const preview = value =>
            html`<ui-tooltip class="w-full" .content=${value}>
                <code class="whitespace-pre">${value.trim() ? value.replaceAll('\n', '↵ ') : JSON.stringify(value)}</code>
            </ui-tooltip>`;
        const action = 'rounded px-2 py-1.5 enabled:hover:bg-slate-100 disabled:opacity-35';
        return [
            { label: '顺序', class: 'tabular-nums text-muted', render: (_, i) => i + 1 },
            {
                label: '规则名称',
                class: 'max-w-44 font-medium',
                render: rule => html`<ui-tooltip class="w-full" .content=${rule.name || '未命名规则'}></ui-tooltip>`
            },
            {
                label: '模式 / 作用范围',
                class: 'w-px',
                render: rule => html`<span class="inline-flex items-center gap-1.5 whitespace-nowrap">
                    ${matchModes[rule.match_mode]}
                    <ui-tooltip always info="作用范围" .content=${rule.scopes.map(scope => filterScopes[scope]).join('、')}></ui-tooltip>
                </span>`
            },
            { label: '匹配内容', class: textColumn, render: rule => preview(rule.match_text) },
            {
                label: '替换内容',
                class: textColumn,
                render: rule => (rule.replace_text ? preview(rule.replace_text) : html`<span class="text-muted">删除匹配内容</span>`)
            },
            { label: '近 7 天命中', class: 'tabular-nums', render: rule => rule.hit_count ?? '—' },
            {
                label: '状态',
                render: (rule, i) =>
                    html`<button
                        role="switch"
                        aria-checked=${String(rule.enabled)}
                        aria-label=${'启用规则 ' + (rule.name || i + 1)}
                        ?disabled=${!!this.busy}
                        class="group flex items-center gap-2 rounded py-1.5 disabled:opacity-50"
                        @click=${() => this.submit('update', { id: rule.id, enabled: !rule.enabled })}
                    >
                        <span
                            class="flex h-5 w-9 items-center rounded-full p-0.5 transition-colors ${rule.enabled ? 'justify-end bg-brand group-[:enabled:hover]:bg-brand-hover' : 'bg-slate-400 group-[:enabled:hover]:bg-brand-line'}"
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
        const regex = form.match_mode === 'regex';
        const example = regex && regexExamples.find(item => item.match_text === form.match_text && item.replace_text === form.replace_text);
        const field = 'grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-[7rem_minmax(0,1fr)] sm:gap-4';
        const close = () => {
            this.form = null;
            this.error = '';
        };
        return html`<ui-dialog
            .open=${true}
            size="5xl"
            .heading=${form.id ? '编辑过滤规则' : '新增过滤规则'}
            .dismissible=${!this.busy}
            @dialog-close=${close}
            .content=${html`<form id="filter-form" @submit=${event => this.save(event)}>
                <fieldset class="grid min-w-0 grid-cols-1 gap-5 text-left text-xs" ?disabled=${!!this.busy}>
                    <label class="${field} items-center">
                        规则名称
                        <ui-input placeholder="选填" .value=${form.name} @input=${e => (form.name = e.target.value)}></ui-input>
                    </label>
                    <div class="${field} items-center">
                        <span id="filter-mode-label">匹配模式</span>
                        <div class="flex min-h-6 flex-wrap items-center gap-x-6 gap-y-2">
                            <div class="flex gap-4" role="radiogroup" aria-labelledby="filter-mode-label">
                                ${Object.entries(matchModes).map(([mode, label]) => html`<label class="flex items-center gap-1.5">
                                    <ui-radio name="match-mode" .checked=${form.match_mode === mode}
                                        @change=${() => (this.form = { ...form, match_mode: mode })}></ui-radio>${label}
                                </label>`)}
                            </div>
                            ${regex ? html`<div class="flex flex-wrap items-center gap-1.5" role="group" aria-labelledby="filter-examples-label">
                                <span id="filter-examples-label" class="mr-1 text-muted">插入示例</span>
                                ${regexExamples.map(item => html`<button type="button"
                                    class="rounded-md bg-blue-50 px-2 py-1 text-brand enabled:hover:bg-blue-100 enabled:active:bg-blue-200 disabled:opacity-50"
                                    @click=${() => this.insertExample(item)}>${item.label}</button>`)}
                            </div>` : ''}
                        </div>
                    </div>
                    <div class=${field} role="group" aria-labelledby="filter-scopes-label">
                        <span id="filter-scopes-label">作用范围 <span class="text-muted">（可多选）</span></span>
                        <div class="grid min-w-0 grid-cols-2 gap-3 md:grid-cols-4">
                            ${Object.entries(filterScopes).map(([scope, label]) => html`<ui-checkbox
                                .checked=${form.scopes.includes(scope)}
                                @change=${e => {
                                    const scopes = e.target.checked ? [...form.scopes, scope] : form.scopes.filter(s => s !== scope);
                                    this.form = { ...form, scopes };
                                }}
                                .label=${label}
                                .desc=${scopeHints[scope] || ''}
                            ></ui-checkbox>`)}
                        </div>
                    </div>
                    <div class="${field} items-center">
                        <span>规则状态</span>
                        <ui-checkbox label="启用规则" .checked=${form.enabled} @change=${e => (form.enabled = e.target.checked)}></ui-checkbox>
                    </div>
                    <div class="grid min-w-0 grid-cols-1 gap-5 border-t border-line pt-5 md:grid-cols-2">
                        <div class="grid min-w-0 content-start gap-2">
                            <label for="filter-match" class="font-medium">匹配内容</label>
                            <ui-textarea
                                input-id="filter-match"
                                aria-describedby="filter-match-hint"
                                required
                                input-autofocus
                                rows="12"
                                spellcheck="false"
                                input-class="font-mono"
                                .value=${form.match_text}
                                @input=${e => (this.form = { ...form, match_text: e.target.value })}
                            ></ui-textarea>
                            <p id="filter-match-hint" class="leading-5 text-muted">${regex
                                ? example?.hint || 'Rust 正则，不能匹配空文本，可用 (?i) 忽略大小写。'
                                : '必填，区分大小写。'}</p>
                        </div>
                        <div class="grid min-w-0 content-start gap-2">
                            <label for="filter-replace" class="font-medium">替换内容</label>
                            <ui-textarea
                                input-id="filter-replace"
                                aria-describedby="filter-replace-hint"
                                rows="12"
                                spellcheck="false"
                                input-class="font-mono"
                                .value=${form.replace_text}
                                @input=${e => (this.form = { ...form, replace_text: e.target.value })}
                            ></ui-textarea>
                            <p id="filter-replace-hint" class="whitespace-pre-wrap leading-5 text-muted">${regex
                                ? example?.effect || '支持 $1 和 ${name} 捕获组，$$ 表示美元符号，留空即删除。'
                                : '按原文替换，留空即删除。'}</p>
                        </div>
                    </div>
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
    renderPreview() {
        if (!this.preview) return '';
        const { scope, text, result } = this.preview;
        const close = () => {
            this.error = '';
            this.preview = null;
        };
        const change = patch => {
            this.error = '';
            this.preview = { scope, text, ...patch };
        };
        return html`<ui-dialog
            .open=${true}
            size="4xl"
            heading="规则预览"
            .dismissible=${!this.busy}
            @dialog-close=${close}
            .content=${html`<div class="grid gap-4 text-xs">
                <p class="text-muted">按顺序执行已保存并启用的规则。测试文本不会发送给上游，也不计入命中统计。</p>
                <fieldset ?disabled=${!!this.busy} class="grid grid-cols-2 gap-3 sm:grid-cols-4">
                    <legend class="mb-2 font-medium">测试范围</legend>
                    ${Object.entries(filterScopes).map(([value, label]) => html`<label class="flex items-center gap-1.5">
                        <ui-radio name="test-scope" .checked=${scope === value} @change=${() => change({ scope: value })}></ui-radio>${label}
                    </label>`)}
                </fieldset>
                <label>测试原文 <span class="text-muted">${scopeHints[scope] || ''}</span>
                    <ui-textarea rows="10" input-autofocus spellcheck="false" input-class="mt-2 font-mono"
                        ?disabled=${!!this.busy} .value=${text} @input=${e => change({ text: e.target.value })}></ui-textarea>
                </label>
                ${this.error ? html`<p role="alert" class="text-red-600">${this.error}</p>` : ''}
                ${result ? html`<div aria-live="polite" class="grid min-w-0 gap-2">
                    <p class="font-medium">过滤结果 · 命中 ${result.hits.length} 条规则，共 ${hitTotal(result.hits)} 次</p>
                    <pre class="max-h-56 overflow-auto whitespace-pre-wrap break-all rounded-lg bg-slate-50 p-3 text-sm">${result.text || html`<span class="text-muted">过滤后为空</span>`}</pre>
                    ${filterHitList(result.hits)}
                </div>` : ''}
            </div>`}
            .footer=${html`<ui-button label="关闭" .disabled=${!!this.busy} @button-click=${close}></ui-button>
                <ui-button variant="primary" .label=${this.busy ? '预览中…' : '运行预览'} .disabled=${!!this.busy || !text}
                    @button-click=${() => this.submit('preview', { scope, text })}></ui-button>`}
        ></ui-dialog>`;
    }
    render() {
        return html`<section class="flex h-full min-h-0 flex-col p-4" aria-label="内容过滤">
                <div class="mb-4 flex shrink-0 flex-wrap items-center justify-between gap-3">
                    <p class="text-xs leading-5 text-muted">
                        <span class="font-medium text-ink">
                            已启用 ${this.rules.filter(rule => rule.enabled).length} / ${this.rules.length} 条规则
                        </span>
                        <span class="mx-2 text-slate-300">·</span>发送前按顺序替换选定范围内的文本，保留空格和换行。命中次数按近 7 天的上游请求日志统计。
                    </p>
                    <div class="flex flex-wrap gap-2">
                        <ui-button label="刷新列表" .disabled=${!!this.busy} @button-click=${() => this.load()}></ui-button>
                        <ui-input hidden type="file" accept=".json,application/json" @change=${e => this.importRules(e.target)}></ui-input>
                        <ui-button label="导入规则" .disabled=${!!this.busy} @button-click=${() => this.querySelector('ui-input[type=file]').control.click()}></ui-button>
                        <ui-button label="导出规则" .disabled=${!!this.busy || !this.rules.length} @button-click=${() => this.submit('export', {})}></ui-button>
                        <ui-button label="规则预览" .disabled=${!!this.busy} @button-click=${() => {
                            this.error = '';
                            this.preview = { scope: 'instructions', text: '' };
                        }}></ui-button>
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
            ${this.renderEditor()}
            ${this.renderPreview()}`;
    }
}
customElements.define('filter-panel', FilterPanel);

