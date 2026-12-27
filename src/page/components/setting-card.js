import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import './setting-field.js';
import './tooltip.js';

const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

class UiSettingCard extends LitElement {
    // 一组配置的卡片:group_title 作标题,group_items 每项一行,固定三列且不换行:
    // 配置项 key(标题) | 说明(超出省略,hover 看全文) | 输入控件(必填项前面带红色 *)。
    // 带删除按钮的配置项后面多出一列放"删除";卡片里有这样的配置项时,每一行都为
    // 这一列留出同样的宽度,各行之间前三列的起点仍然对齐。
    // 卡片右上角是这一组的"添加"(只有允许追加配置项的分组才有)、"重置"和"保存",
    // 有改动时才允许重置、保存。
    // values 是编辑中的草稿,saved 是最近一次加载或保存的值。
    static properties = {
        groupKey: { type: String },
        title: { type: String },
        items: { attribute: false },
        values: { attribute: false },
        saved: { attribute: false },
        // 这一组可以在末尾追加配置项(卡片右上角显示"添加")。
        addable: { type: Boolean },
        // 这一组里有配置项被删掉了(保存时要一并提交删除)。
        removed: { type: Boolean },
        busy: { type: Boolean },
        // 这张卡片正在保存(显示"保存中…")。
        saving: { type: Boolean }
    };
    static nextId = 0;
    constructor() {
        super();
        this.groupKey = '';
        this.title = '';
        this.items = [];
        this.values = {};
        this.saved = {};
        this.addable = false;
        this.removed = false;
        this.busy = false;
        this.saving = false;
        this.headingId = 'setting-card-title-' + ++UiSettingCard.nextId;
    }
    createRenderRoot() {
        return this;
    }
    // 本组里改动过的配置项 key(新增的行也算改动)。
    changedKeys() {
        return this.items.map((item, index) => (this.duplicate(item, index) ? '' : item.item_key)).filter(key => key && !same(this.values[key], this.saved[key]));
    }
    // 同一分组内 key 重复时,后出现的那项不参与改动比较和上报,避免互相覆盖。
    duplicate(item, index) {
        return this.items.findIndex(other => other.item_key === item.item_key) !== index;
    }
    changed() {
        return this.changedKeys().length > 0 || this.removed;
    }
    emit(action, detail = {}) {
        this.dispatchEvent(new CustomEvent(action, { bubbles: true, composed: true, detail }));
    }
    relay(item, index, value) {
        if (this.busy || this.duplicate(item, index)) return;
        this.emit('setting-change', { key: item.item_key, value });
    }
    add() {
        if (!this.busy && this.addable) this.emit('setting-add');
    }
    remove(item, index) {
        if (this.busy || !item.item_delete || this.duplicate(item, index)) return;
        this.emit('setting-remove', { key: item.item_key });
    }
    act(action) {
        if (!this.busy && this.changed()) this.emit(action, { keys: this.changedKeys() });
    }
    renderItem(item, index) {
        const title = item.item_title && item.item_title !== item.item_key ? `${item.item_key}(${item.item_title})` : item.item_key;
        const desc = item.item_desc || '';
        // 有删除按钮时,每一行都在最右边留出同样宽的一列,其余行留空。
        const columns = this.items.some(other => other.item_delete) ? 'md:grid-cols-[1fr_1fr_1fr_3.5rem]' : 'md:grid-cols-3';
        return html`<li class="grid items-center gap-x-6 gap-y-2 border-t border-line px-5 py-3 ${columns}">
            <ui-tooltip class="min-w-0" .content=${title}><span class="truncate font-mono text-[13px] text-ink">${title}</span></ui-tooltip>
            <ui-tooltip class="min-w-0" .content=${desc}
                >${desc ? html`<span class="truncate text-xs leading-5 text-muted">${desc}</span>` : ''}</ui-tooltip
            >
            <div class="flex min-w-0 items-start gap-1">
                <span class="w-2 shrink-0 py-2 text-sm leading-5 text-red-600" aria-hidden="true">${item.item_required ? '*' : ''}</span>
                <ui-setting-field
                    class="min-w-0 flex-1"
                    .item=${item}
                    .value=${this.values[item.item_key]}
                    ?disabled=${this.busy}
                    @field-change=${event => this.relay(item, index, event.detail.value)}
                ></ui-setting-field>
            </div>
            ${item.item_delete
                ? html`<div class="flex items-center justify-end">
                      <ui-button
                          class="inline-flex"
                          label="删除"
                          variant="danger"
                          .disabled=${this.busy}
                          @button-click=${() => this.remove(item, index)}
                      ></ui-button>
                  </div>`
                : ''}
        </li>`;
    }
    render() {
        const disabled = this.busy || !this.changed();
        return html`<section class="overflow-hidden rounded-xl border border-line bg-white" aria-labelledby=${this.headingId}>
            <header class="flex items-center justify-between gap-3 px-5 py-3">
                <h2 id=${this.headingId} class="min-w-0 truncate text-sm font-semibold">${this.title}</h2>
                <div class="flex shrink-0 gap-2">
                    ${this.addable
                        ? html`<ui-button label="添加" .disabled=${this.busy} @button-click=${() => this.add()}></ui-button>`
                        : ''}
                    <ui-button label="重置" .disabled=${disabled} @button-click=${() => this.act('setting-reset')}></ui-button>
                    <ui-button
                        label=${this.saving ? '保存中…' : '保存'}
                        variant="primary"
                        .disabled=${disabled}
                        @button-click=${() => this.act('setting-save')}
                    ></ui-button>
                </div>
            </header>
            ${this.items.length
                ? html`<ul class="m-0 list-none p-0">${this.items.map((item, index) => this.renderItem(item, index))}</ul>`
                : html`<p class="border-t border-line px-5 py-6 text-xs text-muted">
                      ${this.addable ? '还没有配置项，点击右上角的“添加”新增。' : '该分组暂无可配置项'}
                  </p>`}
        </section>`;
    }
}
customElements.define('ui-setting-card', UiSettingCard);
