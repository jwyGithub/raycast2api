import { LitElement, html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';
import { message } from '../components.js';
import { settingValue } from '../components/setting-field.js';
import '../components/setting-card.js';

// 系统设置:配置项的分组和类型由后端 list 接口动态下发,页面只按 item_type 渲染。
// INPUT 的值为字符串,留空表示清除这一项的覆盖;INPUT_GROUP 的值为
// [请求体内容, 替换内容]。每张卡片独立重置、保存,保存时只提交这一组里的改动:
// 改过的值、删掉的配置项,以及本次新增的配置项。
class SystemPanel extends LitElement {
    static properties = {
        request: { attribute: false },
        groups: { state: true },
        values: { state: true },
        saved: { state: true },
        // 是否已经成功加载过一次。
        loaded: { state: true },
        // 正在保存的分组标题;同一时刻只允许一个保存请求。
        saving: { state: true },
        error: { state: true }
    };
    constructor() {
        super();
        Object.assign(this, { groups: [], values: {}, saved: {}, loaded: false, saving: '', error: '' });
        // 最近一次加载得到的分组,重置时用它恢复被新增、删除的行。
        this.schema = [];
        // 每一组里被删掉的已有配置项:{ 分组 key: Set(配置项 key) }。
        this.removed = {};
    }
    createRenderRoot() {
        return this;
    }
    clear() {
        this.epoch = {};
        this.schema = [];
        this.removed = {};
        this.groups = [];
        this.values = {};
        this.saved = {};
        this.loaded = false;
        this.saving = '';
        this.error = '';
    }
    disconnectedCallback() {
        this.clear();
        super.disconnectedCallback();
    }
    // 用服务端的分组刷新页面。`saved` 是刚保存过的分组:其余分组里还没保存的输入
    // 和删除保留下来,不被这次刷新冲掉。
    apply(groups, saved) {
        // 其余分组里改动过的配置项,以及删掉的行(整页重新加载时不保留)。
        const changed = new Set(saved ? this.keysOf(this.groups, group => group.group_key !== saved) : []);
        const removed = {};
        for (const [key, keys] of Object.entries(this.removed)) {
            if (keys.size && key !== saved) removed[key] = new Set(keys);
        }
        const listed = groups.map(group => (removed[group.group_key] ? { ...group, group_items: (group.group_items || []).filter(item => !removed[group.group_key].has(item.item_key)) } : group));
        this.schema = groups;
        this.removed = removed;
        this.groups = listed;
        const values = Object.fromEntries(listed.flatMap(group => group.group_items || []).map(item => [item.item_key, settingValue(item, item.item_value)]));
        this.saved = values;
        // 改动过的输入只保留:服务端最新状态里有这一项、并且这一项不在刚保存的分组里。
        this.values = { ...values, ...Object.fromEntries([...changed].filter(key => key in values).map(key => [key, this.values[key]])) };
    }
    keysOf(groups, keep) {
        return groups.flatMap(group => (keep(group) ? group.group_items || [] : []).map(item => item.item_key)).filter(key => JSON.stringify(this.values[key]) !== JSON.stringify(this.saved[key]));
    }
    async load(saved) {
        const epoch = (this.epoch = {});
        this.error = '';
        try {
            const groups = await this.request('list', {});
            if (!this.isConnected || this.epoch !== epoch) return;
            this.apply(Array.isArray(groups) ? groups : [], saved);
            this.loaded = true;
        } catch (error) {
            if (this.isConnected && this.epoch === epoch) this.error = error.message || '加载系统设置失败';
        }
    }
    // 卡片里的重置 / 保存事件带着这一组里改动过的配置项 key。
    keys(event) {
        return event.detail?.keys || [];
    }
    // 发出事件的卡片对应的分组。
    groupOf(event) {
        const target = event?.currentTarget || {};
        return this.groups.find(group =>
            target.groupKey ? group.group_key === target.groupKey : (group.group_title || group.group_key || '') === target.title
        );
    }
    // 把某一组的配置项换成 items,其余分组不变。
    withItems(key, items) {
        this.groups = this.groups.map(group => (group.group_key === key ? { ...group, group_items: items } : group));
    }
    set(key, value) {
        this.values = { ...this.values, [key]: value };
    }
    blank(value) {
        return Array.isArray(value) ? value.every(text => !text.trim()) : !String(value ?? '').trim();
    }
    reset(target) {
        // 传入配置项 key 时只还原这些项的值;传入卡片的事件时还原整张卡片。
        if (!Array.isArray(target)) {
            const group = this.groupOf(target);
            if (!group) return;
            // 可以追加配置项的分组:新增和删除的行一并回到最近一次加载时的样子。
            if (group.group_item_template) {
                const original = this.schema.find(other => other.group_key === group.group_key);
                this.withItems(group.group_key, original?.group_items || []);
                this.removed = { ...this.removed, [group.group_key]: new Set() };
            }
            target = this.keys(target);
        }
        this.values = { ...this.values, ...Object.fromEntries(target.map(key => [key, this.saved[key]])) };
    }
    // 卡片右上角的"添加":按分组给出的模板在末尾加一行。模板的 item_key 是新配置项
    // key 的前缀,页面在它后面接上序号(比这一组里现有和待删除的序号都大 1,避免
    // 新增的行与一次还没保存的删除同名)。
    add(event) {
        const group = this.groupOf(event);
        const template = group?.group_item_template;
        if (!template || this.saving) return;
        const items = group.group_items || [];
        const prefix = template.item_key || '';
        const taken = [...items.map(item => item.item_key), ...(this.removed[group.group_key] || [])];
        const number = Math.max(0, ...taken.map(key => Number(String(key).slice(prefix.length)) || 0)) + 1;
        const key = prefix + number;
        const item = { ...template, item_key: key, item_title: `${template.item_title} ${number}`.trim() };
        this.withItems(group.group_key, [...items, item]);
        this.values = { ...this.values, [key]: settingValue(template, template.item_default) };
    }
    // 删除一行:已有的配置项记下来,保存时一并提交删除;还没保存过的新增行直接去掉。
    remove(event) {
        const group = this.groupOf(event);
        const key = event.detail?.key;
        if (!group || !key || this.saving) return;
        this.withItems(group.group_key, (group.group_items || []).filter(item => item.item_key !== key));
        if (!(key in this.saved)) return;
        const removed = new Set(this.removed[group.group_key]);
        removed.add(key);
        this.removed = { ...this.removed, [group.group_key]: removed };
    }
    // 校验这一组改动过的项;INPUT 去掉首尾空白,INPUT_GROUP 是请求体内容,原样提交。
    outgoing(keys) {
        const items = new Map(this.groups.flatMap(group => group.group_items || []).map(item => [item.item_key, item]));
        const values = {};
        for (const key of keys) {
            const item = items.get(key);
            const value = this.values[key];
            const name = '「' + (item.item_title || item.item_key) + '」';
            const blank = text => !text.trim();
            // INPUT_GROUP 允许只填匹配内容(替换为空即删除命中内容),但不能只填替换内容。
            const problem = Array.isArray(value)
                ? blank(value[0]) && !blank(value[1]) ? '请填写' + name + '中需要匹配的内容' : ''
                : item.item_required && blank(value) ? '请填写' + name : '';
            if (problem) {
                message(problem);
                return null;
            }
            values[key] = Array.isArray(value) ? value : value.trim();
        }
        return values;
    }
    async save(event) {
        if (this.saving) return;
        const group = this.groupOf(event);
        const deleted = [...(this.removed[group?.group_key] || [])];
        const keys = this.keys(event).filter(
            key => JSON.stringify(this.values[key]) !== JSON.stringify(this.saved[key]) && !deleted.includes(key)
        );
        if (!keys.length && !deleted.length) return;
        const values = this.outgoing(keys);
        if (!values) return;
        // 新增的行还没有填写内容时不提交(例如点了"添加"还没有填)。
        const added = [];
        for (const key of Object.keys(values)) {
            if (key in this.saved) continue;
            if (this.blank(this.values[key])) delete values[key];
            else added.push(key);
        }
        if (!Object.keys(values).length && !deleted.length) {
            message('请先填写新增配置项的内容');
            return;
        }
        const body = { values };
        // 新增的配置项单独标出来:服务端据此拒绝覆盖已有的同名配置项。
        if (added.length) body.add = added;
        if (deleted.length) body.delete = deleted;
        const title = event.currentTarget?.title || '';
        this.saving = title;
        const epoch = this.epoch;
        try {
            await this.request('update', body);
            if (!this.isConnected || this.epoch !== epoch) return;
            message('系统设置已保存', 'success');
            // 只有这一张卡片的内容写进了服务端;刷新后其他卡片里没保存的输入保留。
            await this.load(group?.group_key);
        } catch (error) {
            if (this.isConnected && this.epoch === epoch) message(error.message || '保存失败');
        } finally {
            this.saving = '';
        }
    }
    render() {
        if (!this.groups.length) {
            return this.error
                ? html`<div class="grid h-full min-h-0 place-items-center rounded-xl border border-line bg-white p-6" aria-label="系统设置">
                      <div class="grid justify-items-center gap-3 text-center">
                          <p class="text-sm text-ink" role="alert">系统设置加载失败</p>
                          <p class="max-w-xl text-xs leading-5 text-muted">${this.error}</p>
                          <ui-button label="重试" @button-click=${() => this.load()}></ui-button>
                      </div>
                  </div>`
                : !this.loaded
                    ? html`<div class="grid h-full min-h-0 place-items-center text-sm text-muted" role="status" aria-label="系统设置">正在加载系统设置…</div>`
                    : html`<div class="grid h-full min-h-0 place-items-center text-sm text-muted" aria-label="系统设置">暂无可配置的系统项</div>`;
        }
        return html`<section class="min-h-0 overflow-auto p-4" aria-label="系统设置">
            ${this.error
                ? html`<p
                      class="mb-4 rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-600"
                      role="alert"
                  >
                      保存后的最新值未能重新加载：${this.error}
                  </p>`
                : ''}
            <div class="flex flex-col gap-4">
                ${this.groups.map(
                    group => html`<ui-setting-card
                        .groupKey=${group.group_key || ''}
                        .title=${group.group_title || group.group_key || ''}
                        .items=${group.group_items || []}
                        .values=${this.values}
                        .saved=${this.saved}
                        .addable=${!!group.group_item_template}
                        .removed=${!!this.removed[group.group_key]?.size}
                        .busy=${!!this.saving}
                        .saving=${this.saving === (group.group_title || group.group_key || '')}
                        @setting-change=${event => this.set(event.detail.key, event.detail.value)}
                        @setting-add=${event => this.add(event)}
                        @setting-remove=${event => this.remove(event)}
                        @setting-reset=${event => this.reset(event)}
                        @setting-save=${event => this.save(event)}
                    ></ui-setting-card>`
                )}
            </div>
        </section>`;
    }
}
customElements.define('system-panel', SystemPanel);
