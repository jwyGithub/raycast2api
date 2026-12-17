import { LitElement, html, nothing } from 'https://cdn.jsdelivr.net/gh/lit/dist@3/core/lit-core.min.js';

/** 独立图片预览弹窗(原生 <dialog> top-layer,可安全叠加在 ui-dialog 之上)。 */
class UiImagePreview extends LitElement {
    static properties = {
        src: { type: String },
        alt: { type: String },
        title: { type: String }
    };
    constructor() {
        super();
        Object.assign(this, { src: '', alt: '', title: '' });
    }
    createRenderRoot() {
        return this;
    }
    updated() {
        const dialog = this.querySelector('dialog');
        if (!dialog) return;
        if (this.src && !dialog.open) dialog.showModal();
        else if (!this.src && dialog.open) dialog.close();
    }
    disconnectedCallback() {
        this.querySelector('dialog')?.close();
        super.disconnectedCallback();
    }
    show(src, { title = '', alt = '' } = {}) {
        if (!src) return;
        this.src = src;
        this.title = title;
        this.alt = alt || title || '图片预览';
    }
    close() {
        if (!this.src) return;
        this.src = '';
        this.title = '';
        this.alt = '';
    }
    onBackdropClick(event) {
        if (event.target === event.currentTarget) this.close();
    }
    render() {
        return html`<dialog
            class="m-auto max-h-[92dvh] max-w-[92vw] overflow-visible border-0 bg-transparent p-0 text-white shadow-none backdrop:bg-slate-950/75"
            aria-label=${this.title || '图片预览'}
            @cancel=${event => {
                event.preventDefault();
                this.close();
            }}
            @close=${() => {
                if (this.isConnected) this.close();
            }}
            @click=${event => this.onBackdropClick(event)}
        >
            ${this.src
                ? html`<div class="relative flex flex-col items-center gap-2">
                      <div class="flex w-full items-center justify-between gap-4 px-1 text-xs text-white/90">
                          <span class="truncate">${this.title || '图片预览'}</span>
                          <button
                              type="button"
                              class="grid size-8 shrink-0 place-items-center rounded-full bg-black/50 text-lg text-white hover:bg-black/75"
                              aria-label="关闭预览"
                              @click=${() => this.close()}
                          >
                              ×
                          </button>
                      </div>
                      <img
                          src=${this.src}
                          alt=${this.alt}
                          class="max-h-[calc(92dvh-3rem)] max-w-[92vw] rounded-lg bg-slate-900/40 object-contain shadow-2xl"
                      />
                  </div>`
                : nothing}
        </dialog>`;
    }
}
customElements.define('ui-image-preview', UiImagePreview);

const previewHost = document.createElement('ui-image-preview');
document.body.append(previewHost);

export const previewImage = (src, options) => previewHost.show(src, options);
export const closeImagePreview = () => previewHost.close();
