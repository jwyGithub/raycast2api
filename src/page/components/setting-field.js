import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';

const inputClass =
    'w-full rounded-lg border border-line px-3 py-2 text-sm outline-none focus:border-brand disabled:bg-slate-50 disabled:text-muted';

/** 把接口下发的 `item_value` 整理成控件使用的形状;空值与缺省键等价。 */
export function settingValue(item, value) {
    if (item?.item_type === 'INPUT_GROUP')
        return Array.isArray(value) ? [String(value[0] ?? ''), String(value[1] ?? '')] : ['', ''];
    return value == null ? '' : String(value);
}

// item_type -> 渲染函数。后续新增类型(checkbox / switch / select)在这里登记,
// 卡片和系统设置页面不用改;未登记的类型只提示、不报错。
const renderers = {
    INPUT(item, value) {
        const fallback = String(item.item_default ?? '');
        return html`<input
            type="text"
            aria-label=${item.item_title || item.item_key}
            class=${inputClass}
            .value=${value}
            placeholder=${fallback}
            autocomplete="off"
            spellcheck="false"
            ?disabled=${this.disabled}
            @input=${event => this.emit(event.target.value)}
        />`;
    },
    INPUT_GROUP(item, value) {
        return html`<div class="grid gap-2 sm:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] sm:items-center">
                <input
                    type="text"
                    aria-label=${(item.item_title || item.item_key) + '：匹配内容'}
                    class=${inputClass}
                    .value=${value[0]}
                    placeholder="请求体中需要匹配的内容"
                    autocomplete="off"
                    spellcheck="false"
                    ?disabled=${this.disabled}
                    @input=${event => this.emit([event.target.value, value[1]])}
                />
                <span class="hidden text-center text-xs text-muted sm:block" aria-hidden="true">替换为</span>
                <input
                    type="text"
                    aria-label=${(item.item_title || item.item_key) + '：替换内容'}
                    class=${inputClass}
                    .value=${value[1]}
                    placeholder="替换后的内容，留空则删除命中的内容"
                    autocomplete="off"
                    spellcheck="false"
                    ?disabled=${this.disabled}
                    @input=${event => this.emit([value[0], event.target.value])}
                />
            </div>`;
    }
};

class UiSettingField extends LitElement {
    // 单个配置项的输入控件:只认 item_type,不关心卡片布局。
    // 值变化通过冒泡的 field-change 事件上抛,value 的形状由类型决定
    // (INPUT 为字符串,INPUT_GROUP 为 [匹配内容, 替换内容])。
    static properties = {
        item: { attribute: false },
        value: { attribute: false },
        disabled: { type: Boolean }
    };
    createRenderRoot() {
        return this;
    }
    emit(value) {
        this.dispatchEvent(new CustomEvent('field-change', { bubbles: true, composed: true, detail: { value } }));
    }
    render() {
        const item = this.item ?? {};
        const render = renderers[item.item_type];
        return render
            ? render.call(this, item, settingValue(item, this.value))
            : html`<p class="text-xs text-muted">暂不支持的配置类型：${String(item.item_type ?? '未指定')}</p>`;
    }
}
customElements.define('ui-setting-field', UiSettingField);
