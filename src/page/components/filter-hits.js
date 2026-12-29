import { html } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';

export const filterScopes = {
    instructions: '附加系统指令', user: '用户消息', assistant: '助手消息', tool: '工具返回',
    tool_description: '工具描述', tool_parameters: '工具参数说明', tool_arguments: '历史调用参数', tool_name: '工具名称'
};
export const matchModes = { literal: '字面量', regex: '正则表达式' };

export function hitTotal(hits) {
    return hits.reduce((sum, hit) => sum + hit.count, 0);
}

export function filterHitList(hits) {
    return html`<ul class="space-y-2 whitespace-normal text-left text-xs leading-5">
        ${hits.map(hit => html`<li>
            <div class="flex items-baseline justify-between gap-4">
                <span class="min-w-0 break-all font-medium">${hit.name || '未命名规则'} · #${hit.id}</span>
                <span class="shrink-0 tabular-nums">${hit.count} 次</span>
            </div>
            <div class="opacity-75">
                ${matchModes[hit.match_mode]} · ${Object.entries(hit.scopes).map(([scope, count]) => filterScopes[scope] + ' ' + count + ' 次').join('、')}
            </div>
        </li>`)}
    </ul>`;
}
