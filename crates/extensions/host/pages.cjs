// Web pages of extensions: tabs (`createWebviewPanel`) and views in the side bar
// (`registerWebviewViewProvider`). The editor shows them, in the web view of the system;
// here is only what an extension holds of one. See ADR-041.
"use strict";

const { CancellationTokenSource, Disposable, EventEmitter, Uri } = require("./types.cjs");

/** Most pages of one host. */
const MOST = 50;
/** Longest the editor counts what an extension does as an answer to a click in its page. */
const ACTING = 5000;
/** Kinds of pages that can be brought back, over all extensions of a host. */
const MOST_SERIALIZERS = 200;
/** Longest an extension may take to bring a page back. */
const REVIVING = 30_000;

// JSON has no bytes: they travel as text with a mark. The other half is in `page.js`.
const BYTES = "$knurl.bytes";
const KINDS = {
  ArrayBuffer: null, DataView, Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
  Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array,
};
function pack(key, value) {
  // Before `toJSON`, which a Buffer has.
  const own = this[key];
  const view = ArrayBuffer.isView(own);
  if (!view && !(own instanceof ArrayBuffer)) return value;
  const bytes = view ? Buffer.from(own.buffer, own.byteOffset, own.byteLength) : Buffer.from(own);
  return { [BYTES]: bytes.toString("base64"), kind: view ? own.constructor.name : "ArrayBuffer" };
}
function unpack(key, value) {
  if (typeof value?.[BYTES] !== "string") return value;
  // A copy: small buffers share their memory with others.
  const { buffer } = Uint8Array.from(Buffer.from(value[BYTES], "base64"));
  const Kind = Object.hasOwn(KINDS, value.kind) ? KINDS[value.kind] : Uint8Array;
  if (!Kind) return buffer;
  // Bytes that don't fill the kind (5 of them for a Float64Array) come as they are.
  return buffer.byteLength % (Kind.BYTES_PER_ELEMENT ?? 1) === 0 ? new Kind(buffer) : new Uint8Array(buffer);
}

/** What an extension calls a `Webview`. */
class Webview {
  constructor(page, options) {
    Object.defineProperty(this, "page", { value: page });
    this.given = { html: "", options: options ?? {} };
    this.heard = new EventEmitter();
    this.onDidReceiveMessage = this.heard.event;
  }
  get html() {
    return this.given.html;
  }
  set html(html) {
    this.page.check();
    this.given.html = String(html);
    this.page.changed();
  }
  get options() {
    return this.given.options;
  }
  set options(options) {
    this.page.check();
    this.given.options = options ?? {};
    this.page.changed();
  }
  get cspSource() {
    return this.page.extension.site;
  }
  asWebviewUri(uri) {
    if (uri.scheme !== "file") return uri;
    const authority = this.page.extension.site.replace("https://", "");
    // One of another computer keeps its name, so that it is refused and not mistaken.
    const file = uri.authority ? `//${uri.authority}${uri.path}` : uri.path;
    const drive = /^\/[a-zA-Z]:/.test(file) ? file.slice(1) : file;
    return new Uri("https", authority, `/file/${drive}`, uri.query, uri.fragment);
  }
  async postMessage(message) {
    const { page } = this;
    if (page.closed) return false;
    page.flush();
    page.tell("post", { json: JSON.stringify(message, pack) ?? "null" });
    return page.visible || page.kept;
  }
}

class Page {
  constructor(pages, extension, about, options) {
    const { host } = pages;
    Object.assign(this, { pages, host, extension });
    this.id = pages.next++;
    this.closed = false;
    this.visible = true;
    this.active = about.focus;
    this.kept = !!about.retain;
    this.dirty = false;
    this.events = { closed: new EventEmitter(), changed: new EventEmitter() };
    /** Done with its first text, or when it is closed. */
    this.filled = new Promise((resolve) => (this.fill = resolve));
    this.webview = new Webview(this, options);
    pages.all.set(this.id, this);
    this.tell("open", { extension: extension.id, ...about });
  }

  check() {
    if (this.closed) throw new Error("Webview is disposed");
  }
  tell(what, more) {
    this.host.notify("knurl/page", { page: this.id, do: what, ...more });
  }

  /** Most set the text and its options one after the other: told once. */
  changed() {
    if (this.dirty) return;
    this.dirty = true;
    setImmediate(() => this.flush());
  }
  flush() {
    if (!this.dirty || this.closed) return;
    this.dirty = false;
    const { html, options } = this.webview.given;
    const { root } = this.host;
    const roots = options.localResourceRoots ?? [this.extension.told.extensionUri, ...(root ? [Uri.file(root)] : [])];
    this.tell("load", {
      html,
      scripts: !!options.enableScripts,
      commands: !!options.enableCommandUris,
      roots: roots.filter((uri) => uri?.scheme === "file").map((uri) => uri.fsPath),
    });
    this.fill();
  }

  async said(json) {
    const message = JSON.parse(json, unpack);
    const answers = [...this.webview.heard.listeners].map(async ({ call }) => call(message));
    for (const answer of answers) answer.catch((error) => this.host.failed(this.extension, error));
    let late;
    const enough = new Promise((resolve) => (late = setTimeout(resolve, ACTING)));
    await Promise.race([Promise.allSettled(answers), enough]);
    clearTimeout(late);
  }

  /** Closed by the extension, or `gone`: by the editor. */
  close(gone) {
    if (this.closed) return;
    this.closed = true;
    this.visible = this.active = false;
    this.pages.all.delete(this.id);
    if (!gone) this.tell("close");
    this.fill();
    this.events.closed.fire();
  }
}

function serializerKey(extension, viewType) {
  return `${extension.id}\n${viewType}`;
}

class Pages {
  constructor(host) {
    this.host = host;
    this.all = new Map();
    this.next = 1;
    /** What brings pages back, by extension and kind of page. */
    this.serializers = new Map();
  }

  /** Fails if there can be no page (more). */
  check(extension) {
    if (!extension.site) {
      const what = `web pages (${this.host.noPages ?? "there are none here"})`;
      this.host.missing(extension, what);
      throw new Error(`Knurl does not show ${what}`);
    }
    if (this.all.size >= MOST) throw new Error("too many web pages are open");
  }

  /** `revive`: the editor's number for the tab the page goes back into; `custom`: for the
   * tab it is the editor of a file in. */
  panel(extension, viewType, title, show, options = {}, revive = undefined, custom = undefined) {
    this.check(extension);
    const column = typeof show === "object" ? show?.viewColumn : show;
    const beside = column === -2 || column > 1;
    const focus = !show?.preserveFocus;
    const about = {
      title: String(title),
      viewType: String(viewType),
      beside,
      focus,
      retain: !!options.retainContextWhenHidden,
      revive,
      custom,
    };
    const page = new Page(this, extension, about, options);
    const { webview, events } = page;
    let icon;
    const panel = {
      viewType,
      webview,
      options,
      get title() {
        return about.title;
      },
      set title(title) {
        page.check();
        about.title = String(title);
        page.tell("title", { title: about.title });
      },
      get iconPath() {
        return icon;
      },
      set iconPath(path) {
        icon = path;
      },
      get visible() {
        return page.visible;
      },
      get active() {
        return page.active;
      },
      get viewColumn() {
        return page.closed ? undefined : beside ? 2 : 1;
      },
      onDidDispose: events.closed.event,
      onDidChangeViewState: (listener, self, all) =>
        events.changed.event(() => listener.call(self, { webviewPanel: panel }), undefined, all),
      reveal: (_, preserveFocus) => {
        page.check();
        page.tell("show", { focus: !preserveFocus });
      },
      dispose: () => page.close(),
    };
    return panel;
  }

  /** The page in the side bar's `view`, made when the view is seen for the first time. */
  async resolve(view, provider, retain) {
    const { extension, events, about } = view;
    this.check(extension);
    const page = new Page(this, extension, { view: view.id, title: view.id, retain }, {});
    const shown = events.shown.event(({ visible }) => {
      page.visible = visible;
      page.events.changed.fire();
    });
    page.events.closed.event(() => shown.dispose());
    const handle = {
      viewType: view.id,
      webview: page.webview,
      get visible() {
        return page.visible;
      },
      onDidDispose: page.events.closed.event,
      onDidChangeVisibility: page.events.changed.event,
      show: () => {
        this.host.request("knurl/showView", { view: view.id }).catch(() => {});
      },
    };
    for (const name of ["title", "description", "badge"]) {
      Object.defineProperty(handle, name, {
        get: () => about[name],
        set: (value) => {
          about[name] = value;
          this.host.viewsChanged();
        },
      });
    }
    const filling = (async () => {
      const { token } = new CancellationTokenSource();
      await provider.resolveWebviewView(handle, { state: undefined }, token);
      page.flush();
    })();
    let passed = false;
    filling.catch((error) => {
      page.close();
      // Before that, whoever asked for the page hears of it.
      if (passed) this.host.failed(extension, error);
    });
    // Some are busy with it for as long as it is open: it is shown with its first text.
    await Promise.race([filling, page.filled]);
    passed = true;
    return page;
  }

  /** Brings back a page of the last session, as the extension's serializer makes it again. */
  async revive({ extension: id, viewType, title, state, revive }) {
    const extension = this.host.extensions.get(id);
    if (!extension || typeof viewType !== "string") return { revived: false };
    await this.host.activate(`onWebviewPanel:${viewType}`);
    const serializer = this.serializers.get(serializerKey(extension, viewType));
    if (!serializer) return { revived: false };
    const panel = this.panel(extension, viewType, title, { preserveFocus: true }, {}, revive);
    let stored;
    try {
      stored = typeof state === "string" ? JSON.parse(state, unpack) : undefined;
    } catch {
      stored = undefined;
    }
    let late;
    const slow = new Promise((_, reject) => {
      late = setTimeout(() => reject(new Error("it took too long to bring a page back")), REVIVING);
    });
    try {
      await Promise.race([serializer.deserializeWebviewPanel(panel, stored), slow]);
    } catch (error) {
      panel.dispose();
      this.host.failed(extension, error);
      throw error;
    } finally {
      clearTimeout(late);
    }
    return { revived: true };
  }

  /** The functions of `window` for them. */
  api(extension) {
    return {
      createWebviewPanel: (type, title, show, options) => this.panel(extension, type, title, show, options),
      registerWebviewPanelSerializer: (viewType, serializer) => {
        const key = serializerKey(extension, viewType);
        if (typeof serializer?.deserializeWebviewPanel !== "function") {
          throw new Error("a serializer needs deserializeWebviewPanel");
        }
        if (this.serializers.has(key)) throw new Error(`a serializer for ${viewType} is already registered`);
        if (this.serializers.size >= MOST_SERIALIZERS) throw new Error("too many serializers");
        this.serializers.set(key, serializer);
        // From now on its pages of this kind are kept with the session.
        this.host.notify("knurl/pageSerializer", { extension: extension.id, viewType: String(viewType) });
        return new Disposable(() => {
          if (this.serializers.get(key) !== serializer) return;
          this.serializers.delete(key);
          this.host.notify("knurl/pageSerializer", {
            extension: extension.id,
            viewType: String(viewType),
            gone: true,
          });
        });
      },
      registerWebviewViewProvider: (id, provider, options) => {
        // Some have pages for views that only another editor has.
        if (!this.host.views.has(extension, id)) {
          this.host.output("Extensions", [`${extension.name} has a page for a view it does not name: ${id}`]);
          return new Disposable(() => {});
        }
        const view = this.host.views.view(extension, id);
        const retain = !!options?.webviewOptions?.retainContextWhenHidden;
        const web = { provider, make: () => this.resolve(view, provider, retain) };
        view.giveWeb(web);
        return new Disposable(() => view.web === web && view.giveWeb(undefined));
      },
    };
  }

  // ------------------------------------------------------------- what the editor says

  async said({ page, json }) {
    await this.all.get(page)?.said(json);
  }
  did({ page: id, what, visible, active }) {
    const page = this.all.get(id);
    if (!page) return;
    if (what === "closed") return page.close(true);
    // Those in the side bar hear of it as views do.
    if (page.visible === visible && page.active === active) return;
    Object.assign(page, { visible, active });
    page.events.changed.fire();
  }
}

module.exports = { Pages };
