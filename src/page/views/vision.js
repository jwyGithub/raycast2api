import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import { formatDate } from '../utils.js';
import { message, previewImage, closeImagePreview } from '../components.js';

const kindLabels = { vision: '识图', generation: '生图' };
const kindOptions = [['', '全部'], ...Object.entries(kindLabels)];

class VisionPanel extends LitElement {
    static properties = {
        request: { attribute: false },
        items: { state: true },
        page: { state: true },
        total: { state: true },
        pages: { state: true },
        pageSize: { state: true },
        kind: { state: true },
        accountEmail: { state: true },
        requestId: { state: true },
        loading: { state: true },
        error: { state: true },
        detailHash: { state: true },
        detail: { state: true },
        detailLoading: { state: true },
        detailError: { state: true },
        referencePreviews: { state: true }
    };
    constructor() {
        super();
        Object.assign(this, {
            items: [],
            page: 1,
            total: 0,
            pages: 0,
            pageSize: 20,
            kind: '',
            accountEmail: '',
            requestId: '',
            loading: false,
            error: '',
            filters: {},
            detailHash: '',
            detail: null,
            detailLoading: false,
            detailError: '',
            detailVersion: 0,
            referencePreviews: {}
        });
    }
    createRenderRoot() {
        return this;
    }
    async load() {
        if (this.loading) return;
        this.loading = true;
        this.error = '';
        try {
            let data = await this.request('list', { page: this.page, page_size: this.pageSize, ...this.filters });
            if (data.total_pages && this.page > data.total_pages) {
                this.page = data.total_pages;
                data = await this.request('list', { page: this.page, page_size: this.pageSize, ...this.filters });
            }
            this.items = data.items || [];
            this.total = data.total || 0;
            this.pages = data.total_pages || 0;
        } catch (error) {
            this.error = error.message || '加载 Vision 记录失败';
            message(this.error);
        } finally {
            this.loading = false;
        }
    }
    search(event) {
        event?.preventDefault();
        if (this.loading) return;
        this.filters = {
            ...(this.kind ? { kind: this.kind } : {}),
            ...(this.accountEmail.trim() ? { account_email: this.accountEmail.trim() } : {}),
            ...(this.requestId.trim() ? { request_id: this.requestId.trim() } : {})
        };
        this.page = 1;
        this.load();
    }
    reset() {
        if (this.loading) return;
        this.kind = '';
        this.accountEmail = '';
        this.requestId = '';
        this.filters = {};
        this.page = 1;
        this.load();
    }
    changePage(page) {
        if (this.loading || page < 1 || page > this.pages) return;
        this.page = page;
        this.load();
    }
    revokeReferencePreviews() {
        for (const url of Object.values(this.referencePreviews || {})) {
            if (url) URL.revokeObjectURL(url);
        }
        this.referencePreviews = {};
    }
    disconnectedCallback() {
        super.disconnectedCallback();
        this.closeDetail();
    }
    async openDetail(contentHash) {
        const version = ++this.detailVersion;
        this.revokeReferencePreviews();
        this.detailHash = contentHash;
        this.detail = null;
        this.detailError = '';
        this.detailLoading = true;
        try {
            const detail = await this.request('detail', { content_hash: contentHash });
            if (version !== this.detailVersion) return;
            this.detail = detail;
            const refs = detail?.reference_images || [];
            if (refs.length) {
                this.loadReferencePreviews(refs, version);
            }
        } catch (error) {
            if (version === this.detailVersion) {
                this.detailError = error.message || '加载详情失败';
                message(this.detailError);
            }
        } finally {
            if (version === this.detailVersion) this.detailLoading = false;
        }
    }
    /** 参考图走带 X-Dashboard-Request 头的 authenticated fetch(同生图工作台预览),
        不能用裸 <img src> —— 会话校验要求自定义头。 */
    async loadReferencePreviews(refs, version) {
        const hashes = [...new Set(refs.map(ref => ref.content_hash).filter(hash => /^[0-9a-f]{32}$/.test(hash)))];
        await Promise.all(
            hashes.map(async hash => {
                try {
                    const blob = await this.request(`/v1/vision/images/${hash}`, undefined, { accept: 'image/*', method: 'GET' });
                    const url = URL.createObjectURL(blob);
                    if (version !== this.detailVersion) {
                        URL.revokeObjectURL(url);
                        return;
                    }
                    this.referencePreviews = { ...this.referencePreviews, [hash]: url };
                } catch {}
            })
        );
    }
    async remove(item) {
        if (!window.confirm(`确定删除这条 ${kindLabels[item.kind] || item.kind} 记录吗?最后一处引用删除后图片文件会一并清除。`)) return;
        try {
            await this.request('delete', { id: item.id });
            message('已删除', 'success');
            if (this.detailHash === item.content_hash) this.closeDetail();
            if (!this.loading) await this.load();
            else this.load().catch(() => {});
        } catch (error) {
            message(error.message || '删除失败');
        }
    }
    closeDetail() {
        this.detailHash = '';
        this.detail = null;
        this.detailVersion++;
        closeImagePreview();
        this.revokeReferencePreviews();
    }
    bytes(value) {
        if (value == null) return '—';
        if (value < 1024) return value + ' B';
        if (value < 1048576) return (value / 1024).toFixed(1) + ' KB';
        return (value / 1048576).toFixed(1) + ' MB';
    }
    formatArguments(value) {
        if (!value) return '暂无记录';
        try {
            return JSON.stringify(JSON.parse(value), null, 2);
        } catch {
            return value;
        }
    }
    columns() {
        const mono = (key, width) => ({
            class: `${width} truncate font-mono`,
            title: item => item[key] || '',
            render: item => item[key] || '—'
        });
        return [
            {
                label: '请求时间',
                class: 'tabular-nums whitespace-nowrap',
                render: item => formatDate(item.created_at)
            },
            {
                label: '请求 ID',
                render: item =>
                    html`<button
                        class="max-w-64 truncate text-left font-mono hover:underline"
                        title=${item.request_id}
                        @click=${() => this.openDetail(item.content_hash)}
                    >
                        ${item.request_id}
                    </button>`
            },
            { label: '账号', ...mono('account_email', 'max-w-56') },
            { label: '请求模型', ...mono('requested_model', 'max-w-48') },
            { label: '上游模型', ...mono('upstream_model', 'max-w-48') },
            {
                label: '类型',
                render: item =>
                    html`<span class="inline-flex items-center gap-1">
                        <span
                            class="rounded px-1.5 py-0.5 text-xs ${item.kind === 'generation'
                                ? 'bg-amber-100 text-amber-700'
                                : 'bg-slate-100 text-slate-700'}"
                        >
                            ${kindLabels[item.kind] || item.kind}
                        </span>
                        ${item.kind === 'vision'
                            ? html`<span
                                  class="rounded px-1.5 py-0.5 text-xs ${item.cache_hit
                                      ? 'bg-emerald-100 text-emerald-700'
                                      : 'bg-slate-100 text-slate-400'}"
                                  title=${item.cache_hit ? '命中 fileId 缓存,本轮未重新上传' : '本轮重新上传了图片'}
                              >
                                  ${item.cache_hit ? '缓存命中' : '新上传'}
                              </span>`
                            : ''}
                    </span>`
            },
            { label: '图片大小', class: 'tabular-nums text-muted', render: item => this.bytes(item.image_size) },
            {
                label: '操作',
                render: item =>
                    html`<div class="flex gap-1.5">
                        <button
                            class="rounded-md border border-line px-2 py-1 hover:bg-slate-100"
                            @click=${() => this.openDetail(item.content_hash)}
                        >
                            查看
                        </button>
                        <button
                            class="rounded-md border border-line px-2 py-1 text-red-600 hover:bg-red-50"
                            @click=${() => this.remove(item)}
                        >
                            删除
                        </button>
                    </div>`
            }
        ];
    }
    renderDetailSummary(detail) {
        const fields = [
            ['请求 ID', detail.request_id],
            ['创建时间', formatDate(detail.created_at)],
            ['账号', detail.account_email],
            ['请求模型', detail.requested_model || '—'],
            ['上游模型', detail.upstream_model || '—']
        ];
        // 生图:上游原始图片地址(下载前),溯源用;点击复制。
        if (detail.upstream_url) {
            fields.push(['上游图片地址', detail.upstream_url, true]);
        }
        return html`<dl
            class="grid shrink-0 grid-cols-[minmax(9rem,1.2fr)_minmax(9rem,1.2fr)_minmax(9rem,1fr)_minmax(9rem,1.2fr)_minmax(8rem,1fr)_minmax(8rem,1fr)] gap-x-4 overflow-x-auto text-left text-xs leading-5"
        >
            ${fields.map(
                ([label, value, copyable]) =>
                    html`<div class="flex min-w-0 items-baseline gap-1.5">
                        <dt class="shrink-0 whitespace-nowrap text-muted">${label}</dt>
                        <dd
                            class="min-w-0 flex-1 font-mono ${copyable ? 'cursor-pointer hover:underline' : ''}"
                            @click=${copyable
                                ? () =>
                                      navigator.clipboard
                                          ?.writeText(value)
                                          .then(() => message('已复制图片地址', 'success'))
                                          .catch(() => {})
                                : undefined}
                        >
                            <ui-tooltip .content=${value ?? '—'}></ui-tooltip>
                        </dd>
                    </div>`
            )}
        </dl>`;
    }
    renderDetailContent() {
        const detail = this.detail;
        const refs = detail?.reference_images || [];
        return html`<div class="log-detail-content grid h-[min(54rem,82dvh)] min-h-52 grid-rows-[auto_minmax(0,2fr)_minmax(0,1fr)] gap-4">
            ${detail ? this.renderDetailSummary(detail) : ''}
            <section
                data-kind="headers"
                class="log-region relative flex min-h-0 min-w-0 flex-col items-center justify-center rounded-lg border bg-slate-50 p-4"
            >
                <h3 class="log-region-label absolute left-2 top-0 -translate-y-1/2 rounded-md px-2 text-xs leading-5 font-semibold">
                    图片预览
                </h3>
                ${detail?.image_data_url
                    ? html`<button
                          type="button"
                          class="flex h-full w-full min-h-0 min-w-0 cursor-zoom-in items-center justify-center rounded"
                          aria-label="放大查看图片"
                          title="点击查看大图"
                          @click=${() => previewImage(detail.image_data_url, { title: '图片预览', alt: 'vision image' })}
                      >
                          <img src=${detail.image_data_url} alt="vision image" class="max-h-full max-w-full rounded object-contain" />
                      </button>`
                    : html`<p class="text-xs text-muted">图片文件已丢失或尚未加载</p>`}
            </section>
            <div class="grid min-h-0 min-w-0 ${refs.length ? 'grid-cols-2 max-[700px]:grid-cols-1' : 'grid-cols-1'} gap-4">
                ${refs.length
                    ? html`<section
                          data-kind="references"
                          class="log-region relative flex min-h-0 min-w-0 flex-col rounded-lg border bg-slate-50"
                      >
                          <h3 class="log-region-label absolute left-2 top-0 -translate-y-1/2 rounded-md px-2 text-xs leading-5 font-semibold">
                              参考图（${refs.length} 张）
                          </h3>
                          <div class="flex min-h-0 min-w-0 flex-1 flex-wrap content-start items-start gap-2.5 overflow-auto overscroll-contain p-3 pt-4">
                              ${refs.map((ref, index) => {
                                  const src = this.referencePreviews[ref.content_hash];
                                  const label = `参考图 ${index + 1}（${this.bytes(ref.image_size)}）`;
                                  return html`<button
                                      type="button"
                                      class="group relative flex h-20 w-20 shrink-0 items-center justify-center overflow-hidden rounded border border-line bg-white transition-opacity hover:opacity-85 ${src ? 'cursor-zoom-in' : ''}"
                                      title=${src ? `点击预览 ${label}` : label}
                                      ?disabled=${!src}
                                      @click=${() => src && previewImage(src, { title: label, alt: `参考图 ${index + 1}` })}
                                  >
                                      ${src
                                          ? html`<img src=${src} alt=${`参考图 ${index + 1}`} class="h-full w-full object-cover" />`
                                          : html`<span class="text-[10px] text-muted">${index + 1}</span>`}
                                  </button>`;
                              })}
                          </div>
                      </section>`
                    : ''}
                <section data-kind="body" class="log-region relative flex min-h-0 min-w-0 flex-col rounded-lg border">
                    <h3 class="log-region-label absolute left-2 top-0 -translate-y-1/2 rounded-md px-2 text-xs leading-5 font-semibold">
                        ${detail?.kind === 'vision' ? '回答摘要（本请求响应文本 · 仅诊断参考）' : '生图参数（gpt_image arguments）'}
                    </h3>
                    <button
                        type="button"
                        class="log-region-copy absolute right-2 top-1.5 grid size-7 place-items-center rounded-md"
                        aria-label="复制内容"
                        title="复制内容"
                        @click=${() =>
                            navigator.clipboard
                                ?.writeText(this.formatArguments(detail?.kind === 'vision' ? detail?.answer_preview : detail?.arguments))
                                .then(() => message('已复制到剪贴板', 'success'))
                                .catch(() => {})}
                    >
                        <svg
                            viewBox="0 0 16 16"
                            class="size-4"
                            fill="none"
                            stroke="currentColor"
                            stroke-linecap="round"
                            stroke-linejoin="round"
                            aria-hidden="true"
                        >
                            <rect x="5.5" y="5.5" width="8" height="8" rx="1.5"></rect>
                            <path d="M3 10.5H2.5V4A1.5 1.5 0 0 1 4 2.5h6.5V3"></path>
                        </svg>
                    </button>
                    <pre
                        class="min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain rounded-lg whitespace-pre-wrap pb-2.5 pl-3 pr-11 pt-3 font-mono text-xs leading-5 [overflow-wrap:anywhere]"
                        tabindex="0"
                        aria-label="详情内容"
                    >
${this.formatArguments(detail?.kind === 'vision' ? detail?.answer_preview : detail?.arguments)}</pre
                    >
                </section>
            </div>
        </div>`;
    }
    render() {
        return html`<div class="mx-auto flex h-full min-h-0 w-full flex-col px-4 pt-4 max-[700px]:px-5">
            <form class="mb-4 flex shrink-0 flex-wrap items-center gap-3" @submit=${this.search}>
                <div class="grid min-w-0 flex-[1_1_40rem] grid-cols-3 gap-3 max-[700px]:grid-cols-1">
                    <div class="grid grid-cols-[2.5rem_minmax(0,1fr)] items-center gap-2">
                        <span class="whitespace-nowrap text-xs text-muted">类型</span>
                        <ui-select
                            class="block w-full min-w-0 [&_button]:min-w-0"
                            label="类型"
                            .options=${kindOptions}
                            .value=${this.kind}
                            .disabled=${this.loading}
                            @select-change=${e => (this.kind = e.detail.value)}
                        ></ui-select>
                    </div>
                    <div class="grid grid-cols-[2.5rem_minmax(0,1fr)] items-center gap-2">
                        <label for="vision-account" class="whitespace-nowrap text-xs text-muted">账号</label>
                        <input
                            id="vision-account"
                            class="h-9 w-full min-w-0 rounded-lg border border-line bg-white px-3 text-[13px]"
                            placeholder="账号邮箱（可选）"
                            .value=${this.accountEmail}
                            @input=${e => (this.accountEmail = e.target.value)}
                        />
                    </div>
                    <div class="grid grid-cols-[2.5rem_minmax(0,1fr)] items-center gap-2">
                        <label for="vision-request-id" class="whitespace-nowrap text-xs text-muted">请求 ID</label>
                        <input
                            id="vision-request-id"
                            class="h-9 w-full min-w-0 rounded-lg border border-line bg-white px-3 text-[13px]"
                            placeholder="输入完整客户端请求 ID"
                            .value=${this.requestId}
                            @input=${e => (this.requestId = e.target.value)}
                        />
                    </div>
                </div>
                <div class="flex flex-wrap items-center gap-3">
                    <button class="h-9 rounded-lg bg-brand px-4 text-[13px] text-white disabled:opacity-40" ?disabled=${this.loading}>
                        查询
                    </button>
                    <ui-button class="inline-flex" label="重置" .disabled=${this.loading} @button-click=${this.reset}></ui-button>
                    <ui-button
                        class="inline-flex"
                        label=${this.loading ? '刷新中…' : '刷新列表'}
                        .disabled=${this.loading}
                        @button-click=${this.load}
                    ></ui-button>
                </div>
            </form>
            <ui-table
                class="min-h-0 flex-1"
                caption="Vision 记录，按创建顺序倒序显示"
                .columns=${this.columns()}
                .rows=${this.items}
                .loading=${this.loading}
                .empty=${this.loading ? '正在加载记录…' : this.error ? '记录加载失败，请重试' : '暂无符合条件的记录'}
                pagination
                .page=${this.page}
                .pages=${this.pages}
                .total=${this.total}
                .pageSize=${this.pageSize}
                .summary=${`共 ${this.total} 条记录`}
                @page-change=${e => this.changePage(e.detail.page)}
                @page-size-change=${e => {
                    this.pageSize = e.detail.pageSize;
                    this.page = 1;
                    this.load();
                }}
            ></ui-table>
            <ui-dialog
                .open=${!!this.detailHash}
                heading="图片详情"
                size="7xl"
                @dialog-close=${this.closeDetail}
                .content=${this.detailLoading
                    ? html`<p class="text-xs text-muted" role="status">正在加载详情…</p>`
                    : this.detailError
                      ? html`<div role="alert" class="flex items-center justify-between gap-3 text-xs text-red-700">
                            <span>详情加载失败</span>
                            <ui-button class="inline-flex" label="重试" @button-click=${() => this.openDetail(this.detailHash)}></ui-button>
                        </div>`
                      : this.renderDetailContent()}
            ></ui-dialog>
        </div>`;
    }
}
customElements.define('vision-panel', VisionPanel);

