const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { runInNewContext } = require('node:vm');

function mount(file, globals = {}) {
    let Element;
    const source = ['components/clipboard.js', file].map(path =>
        readFileSync(join(__dirname, '../../src/page', path), 'utf8').replace(/^export /gm, '')
    ).join('\n');
    runInNewContext(source.replace(/^import .*;\r?\n/gm, ''), {
        LitElement: class {
            isConnected = true;
            querySelector() { return null; }
            querySelectorAll() { return []; }
        },
        html: (parts, ...values) => ({ parts, values }),
        nothing: null,
        closeImagePreview() {},
        customElements: { define: (_, element) => { Element = element; } },
        ...globals
    }, { filename: file });
    return new Element();
}

module.exports = mount;
