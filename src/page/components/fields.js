// 同步挂载到 Light DOM，确保弹窗打开和日期选择器初始化时原生控件已经可用。
class UiControl extends HTMLElement {
    static observedAttributes = [
        'input-id', 'input-class', 'input-autofocus', 'name', 'disabled', 'required',
        'aria-label', 'aria-invalid', 'aria-describedby'
    ];
    constructor(tag = 'input') {
        super();
        this.control = document.createElement(tag);
    }
    connectedCallback() {
        if (this.control.parentNode !== this) this.append(this.control);
    }
    attributeChangedCallback(name, previous, value) {
        const attr = name.replace(/^input-/, '');
        if (value === null) this.control.removeAttribute(attr);
        else this.control.setAttribute(attr, value);
    }
    get value() { return this.control.value; }
    set value(value) {
        if (this.control.value !== value) this.control.value = value ?? '';
    }
    get disabled() { return this.control.disabled; }
    set disabled(value) { this.toggleAttribute('disabled', value); }
    focus(options) { this.control.focus(options); }
}

const textAttributes = [
    ...UiControl.observedAttributes, 'placeholder', 'readonly', 'autocomplete', 'spellcheck', 'minlength', 'maxlength'
];

class UiInput extends UiControl {
    static observedAttributes = [...textAttributes, 'type', 'min', 'max', 'step', 'inputmode', 'pattern', 'accept', 'multiple'];
}

class UiTextarea extends UiControl {
    static observedAttributes = [...textAttributes, 'rows'];
    constructor() { super('textarea'); }
}

class UiChoice extends UiControl {
    static observedAttributes = [...UiControl.observedAttributes, 'checked', 'value'];
    constructor(type) {
        super();
        this.control.type = type;
    }
    get checked() { return this.control.checked; }
    set checked(value) { this.control.checked = value; }
}

class UiCheckbox extends UiChoice {
    static observedAttributes = [...UiChoice.observedAttributes, 'label', 'desc'];
    constructor() {
        super('checkbox');
        this.option = document.createElement('label');
        this.caption = document.createElement('span');
        this.caption.className = 'empty:hidden';
        this.option.append(this.control, this.caption);
    }
    connectedCallback() {
        if (this.option.parentNode !== this) this.prepend(this.option);
    }
    attributeChangedCallback(name, previous, value) {
        if (name === 'label' || name === 'desc') this[name] = value;
        else super.attributeChangedCallback(name, previous, value);
    }
    get label() { return this.caption.textContent; }
    set label(value) { this.caption.textContent = value; }
    get desc() { return this.tip?.content || ''; }
    set desc(value) {
        if (!value?.trim()) {
            this.tip?.remove();
            this.tip = null;
            this.control.removeAttribute('aria-description');
            return;
        }
        this.control.setAttribute('aria-description', value);
        if (!this.tip) {
            // 提示图标放在 label 外，点击查看说明时不会切换勾选状态。
            this.tip = document.createElement('ui-tooltip');
            this.tip.className = 'flex-none';
            this.tip.always = true;
            this.tip.info = '查看说明';
            this.append(this.tip);
        }
        this.tip.content = value;
    }
    get indeterminate() { return this.control.indeterminate; }
    set indeterminate(value) { this.control.indeterminate = value; }
}

class UiRadio extends UiChoice {
    constructor() { super('radio'); }
}

customElements.define('ui-input', UiInput);
customElements.define('ui-textarea', UiTextarea);
customElements.define('ui-checkbox', UiCheckbox);
customElements.define('ui-radio', UiRadio);
