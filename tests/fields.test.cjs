const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const fields = {};
class Element {
    children = [];
    attributes = {};
    constructor(tag) { this.tag = tag; }
    append(...children) {
        for (const child of children) child.parentNode = this;
        this.children.push(...children);
    }
    prepend(child) { this.children.unshift(child); child.parentNode = this; }
    remove() { this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1); this.parentNode = null; }
    setAttribute(name, value) { this.attributes[name] = value; }
    removeAttribute(name) { delete this.attributes[name]; }
    toggleAttribute(name, enabled) { this.attributeChangedCallback(name, null, enabled ? '' : null); }
}
runInNewContext(readFileSync(join(__dirname, '../src/page/components/fields.js'), 'utf8'), {
    customElements: { define(name, component) { fields[name] = component; } },
    HTMLElement: Element,
    document: { createElement: tag => new Element(tag) }
});

test('text controls retain their native element and current value on reconnect', () => {
    for (const tag of ['input', 'textarea']) {
        const field = new fields['ui-' + tag]();
        field.value = 'initial';
        field.connectedCallback();
        assert.equal(field.control.tag, tag);
        assert.equal(field.control.value, 'initial');
        field.control.value = 'edited';
        field.connectedCallback();
        assert.deepEqual(field.children, [field.control]);
        assert.equal(field.value, 'edited');
    }
});

test('native fields receive label targets, validation, file and autofocus attributes', () => {
    for (const [tag, attributes] of [
        ['ui-input', ['type', 'min', 'max', 'step', 'pattern', 'inputmode', 'accept', 'multiple', 'autocomplete']],
        ['ui-textarea', ['rows', 'spellcheck', 'readonly']]
    ]) {
        const field = new fields[tag]();
        for (const attr of [...attributes, 'required', 'input-id', 'input-class', 'input-autofocus', 'aria-describedby']) {
            assert.ok(fields[tag].observedAttributes.includes(attr));
            field.attributeChangedCallback(attr, null, 'sample');
            assert.equal(field.control.attributes[attr.replace(/^input-/, '')], 'sample');
        }
        field.disabled = true;
        assert.equal(field.control.attributes.disabled, '');
        field.disabled = false;
        assert.equal(field.control.attributes.disabled, undefined);
    }
});

test('selection fields expose native checked, radio group and mixed selection state', () => {
    for (const type of ['checkbox', 'radio']) {
        const field = new fields['ui-' + type]();
        assert.equal(field.control.type, type);
        field.attributeChangedCallback('name', null, 'scope');
        assert.equal(field.control.attributes.name, 'scope');
        field.checked = true;
        assert.equal(field.control.checked, true);
        field.control.checked = false;
        assert.equal(field.checked, false);
    }
    const all = new fields['ui-checkbox']();
    all.indeterminate = true;
    assert.equal(all.control.indeterminate, true);
    all.control.indeterminate = false;
    assert.equal(all.indeterminate, false);
});

test('checkbox descriptions follow the clickable label and can change without replacing the input', () => {
    const field = new fields['ui-checkbox']();
    field.attributeChangedCallback('label', null, '工具名称');
    field.checked = true;
    field.connectedCallback();
    const [label] = field.children;
    assert.equal(label.tag, 'label');
    assert.equal(label.children[0], field.control);
    assert.equal(label.children[1].textContent, '工具名称');
    assert.equal(field.children.length, 1);
    field.attributeChangedCallback('desc', null, '工具名须唯一');
    const tip = field.children[1];
    assert.equal(tip.tag, 'ui-tooltip');
    assert.equal(tip.always, true);
    assert.ok(tip.info);
    assert.equal(tip.content, '工具名须唯一');
    field.desc = '返回时还原名称';
    field.connectedCallback();
    assert.deepEqual(field.children, [label, tip]);
    assert.equal(tip.content, '返回时还原名称');
    assert.equal(field.control.attributes['aria-description'], tip.content);
    field.desc = '  ';
    assert.deepEqual(field.children, [label]);
    assert.equal(field.control.attributes['aria-description'], undefined);
    assert.equal(field.checked, true);
});
