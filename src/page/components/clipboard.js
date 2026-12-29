// 模态弹窗外的元素无法选中，回退复制时把临时文本框挂到当前容器。
export function copyWithTextarea(container, text) {
    const focus = document.activeElement;
    const field = document.createElement('ui-textarea');
    field.value = text;
    field.control.readOnly = true;
    field.control.style.cssText = 'position:fixed;left:-9999px;top:0';
    container.append(field);
    try {
        field.control.select();
        field.control.setSelectionRange(0, text.length);
        return document.execCommand('copy');
    } catch {
        return false;
    } finally {
        field.remove();
        focus?.focus();
    }
}
