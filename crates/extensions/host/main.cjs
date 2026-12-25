// Runs programs of VS Code extensions for Knurl, which talks to it as to a language
// server, with a few messages more (`knurl/…`). See ADR-032.
//
// An extension is loaded when something it waits for happens, and not before.
"use strict";

const fs = require("node:fs");
const Module = require("node:module");
// What was compiled once is not compiled again: a large extension starts in a third of the
// time. The folder is this host's own.
if (process.argv[2]) Module.enableCompileCache?.(process.argv[2]);
const path = require("node:path");
const { createHash } = require("node:crypto");
const childProcess = require("node:child_process");

const { Connection } = require("./rpc.cjs");
const { Debug } = require("./debug.cjs");
const { Languages, RUN, workspaceEdit } = require("./languages.cjs");
const { Memento } = require("./storage.cjs");
const { Pages } = require("./pages.cjs");
const { CustomEditors } = require("./custom.cjs");
const { Settings } = require("./settings.cjs");
const { Tasks } = require("./tasks.cjs");
const { Terminals } = require("./terminals.cjs");
const { TextDocument } = require("./documents.cjs");
const { TextEditor } = require("./editors.cjs");
const { createApi } = require("./api.cjs");
const { matches } = require("./glob.cjs");
const { Views } = require("./views.cjs");
const { Disposable, EventEmitter, Uri } = require("./types.cjs");

/** Largest file opened as a document for an extension, as the editor takes. */
const LARGEST_DOCUMENT = 64 * 1024 * 1024;

/** Longest an extension may take to end. */
const FAREWELL = 1500;
/** Kept of the environment when the program has limits: nothing that could be a secret. */
const HARMLESS =
  /^(path|pathext|home|homedrive|homepath|userprofile|systemroot|windir|systemdrive|comspec|temp|tmp|tmpdir|lang|lc_\w+|tz|shell|appdata|localappdata|programdata|programfiles.*|os|processor_\w+|number_of_processors|xdg_\w+)$/i;

// The protocol goes over standard output, so nothing else may write there.
const write = process.stdout.write.bind(process.stdout);
process.stdout.write = (text, ...rest) => {
  host.output("Extensions", String(text).split("\n").filter(Boolean));
  rest.findLast((one) => typeof one === "function")?.();
  return true;
};

const host = {
  root: undefined,
  /** Without limits: extensions the user gave full access. */
  full: false,
  dark: true,
  /** Why extensions can't have web pages, if they can't. */
  noPages: undefined,
  settings: new Settings({}),
  extensions: new Map(),
  commands: new Map(),
  documents: new Map(),
  editors: new Map(),
  active: undefined,
  visible: [],
  watchers: new Set(),
  status: new Map(),
  nextStatus: 1,
  events: Object.fromEntries(
    "active visible selection scrolled styled opened closed changed saved settings"
      .split(" ")
      .map((name) => [name, new EventEmitter()]),
  ),
  told: new Set(),

  // --------------------------------------------------------------- telling the editor

  notify: (method, params) => connection.notify(method, params),
  request: (method, params) => connection.request(method, params),

  /** Calls `work` once, after everything that happens now. */
  later(name, work) {
    if (this.planned.has(name)) return;
    this.planned.add(name);
    setImmediate(() => {
      this.planned.delete(name);
      work();
    });
  },
  planned: new Set(),

  statusChanged() {
    this.later("status", () => {
      const items = [...this.status.values()].map((item) => item.told()).filter((item) => item.text);
      this.notify("knurl/status", { items });
    });
  },

  offersChanged() {
    this.later("offers", () => {
      const documents = [...this.documents.values()].map((document) => this.offers(document));
      this.notify("knurl/offers", {
        documents,
        workspaceSymbols: !!this.languages.providers.get("allSymbols")?.length,
      });
    });
  },
  offers(document) {
    return { uri: document.address, capabilities: this.languages.capabilities(document) };
  },

  viewsChanged() {
    this.later("views", () => this.notify("knurl/views", { views: this.views.states() }));
  },

  /** What conditions of menus and views may ask for. */
  setContext(key, value) {
    if (Array.isArray(value)) value = value.map(String);
    else if (value && typeof value === "object") value = Object.keys(value);
    this.notify("knurl/context", { key: String(key), value: value ?? null });
  },

  refresh(what) {
    this.request(`workspace/${what}/refresh`).catch(() => {});
  },

  output(channel, lines) {
    if (!this.lines.has(channel)) this.lines.set(channel, []);
    const all = this.lines.get(channel);
    // An extension that writes without end must not fill the memory.
    if (all.length < 1000) all.push(...lines.slice(0, 1000).map((line) => line.slice(0, 4000)));
    this.later("output", () => {
      for (const [name, text] of this.lines) this.notify("knurl/output", { channel: name, lines: text });
      this.lines.clear();
    });
  },
  lines: new Map(),

  words: (one) => (typeof one === "string" ? one : (one?.stack ?? require("node:util").inspect(one))),

  failed(extension, error) {
    this.output("Extensions", `[${extension?.name ?? "?"}] ${this.words(error)}`.split("\n"));
  },

  /** Says once that an extension asked for something Knurl does not have. */
  missing(extension, what) {
    this.say("knurl/missing", extension, what);
  },
  /** Says once that an extension needs more access than it has. */
  denied(extension, what) {
    if (!this.full) this.say("knurl/denied", extension, what);
  },
  say(method, extension, what) {
    const known = `${method} ${extension?.id} ${what}`;
    if (!extension || this.told.has(known)) return;
    this.told.add(known);
    this.notify(method, { extension: extension.id, what });
  },

  decorate(type, uri, ranges, style = {}) {
    const version = this.documents.get(String(Uri.parse(uri)))?.version;
    this.notify("knurl/decorations", { type: type.key, uri, version, style, ranges });
  },

  async applyEdit(edit) {
    if (!edit.steps.length) return true;
    const answer = await this.request("workspace/applyEdit", {
      edit: workspaceEdit(edit, (uri) => this.opened(uri)),
    });
    if (answer?.applied) return true;
    // Most extensions don't look at the answer.
    const why = answer?.failureReason ?? "the editor did not say why";
    this.output("Extensions", [`An extension's change was not made: ${why}`]);
    return false;
  },

  openLink: (extension, uri) =>
    host.request("knurl/openLink", { extension: extension.name, uri: String(uri) }),

  // --------------------------------------------------------------------- documents

  opened(uri) {
    return this.documents.get(uri) ?? this.documents.get(String(Uri.parse(uri)));
  },
  document(uri) {
    const document = this.opened(uri);
    if (!document) throw new Error("the file is not open");
    return document;
  },
  editor(document) {
    let editor = this.editors.get(document);
    if (!editor) this.editors.set(document, (editor = new TextEditor(document, this)));
    return editor;
  },
  languageIds() {
    return [...new Set([...this.documents.values()].map((d) => d.languageId))];
  },
  /** The document of a file, also of one that is not open. */
  async read(uri) {
    const open = this.opened(String(uri));
    if (open) return open;
    if (uri.scheme !== "file") throw new Error(`Knurl can't open ${uri.scheme}: files`);
    // A document is text to work with whole, as in the editor: a huge file is refused, not
    // read into this program's memory.
    if ((await fs.promises.stat(uri.fsPath)).size > LARGEST_DOCUMENT) {
      throw new Error("the file is too large to open as a document (64 MB)");
    }
    const text = (await fs.promises.readFile(uri.fsPath, "utf8")).replace(/^\ufeff/, "").replace(/\r\n?/g, "\n");
    const languageId = path.extname(uri.fsPath).slice(1) || "plaintext";
    return new TextDocument({ uri: String(uri), languageId, version: 1, text }, async () => false);
  },
  whenOpen(uri) {
    const wanted = String(uri instanceof Uri ? uri : Uri.parse(String(uri)));
    const open = this.opened(wanted);
    if (open) return open;
    return new Promise((resolve, reject) => {
      const late = setTimeout(() => (end.dispose(), reject(new Error("the file did not open"))), 5000);
      const end = this.events.opened.event((document) => {
        if (String(document.uri) !== wanted) return;
        clearTimeout(late);
        end.dispose();
        resolve(document);
      });
    });
  },

  // -------------------------------------------------------------------- extensions

  /** The extension whose code called, by the files on the stack. */
  caller() {
    const stack = new Error().stack;
    return [...this.extensions.values()].find((one) => stack.includes(one.folder + path.sep));
  },

  add({ id, folder, storage, site }) {
    const manifest = JSON.parse(fs.readFileSync(path.join(folder, "package.json"), "utf8"));
    const extension = {
      id,
      folder,
      storage,
      /** The address of its web pages, if it can have some. */
      site,
      manifest,
      name: manifest.displayName?.startsWith("%") ? manifest.name : (manifest.displayName ?? manifest.name),
      events: new Set(manifest.activationEvents ?? []),
      active: undefined,
      exports: undefined,
      isActive: false,
      /** Why it could not start. */
      problem: undefined,
    };
    // These need not be written down.
    for (const { command } of [manifest.contributes?.commands ?? []].flat()) {
      extension.events.add(`onCommand:${command}`);
    }
    for (const { id: language } of manifest.contributes?.languages ?? []) {
      extension.events.add(`onLanguage:${language}`);
    }
    for (const view of Object.values(manifest.contributes?.views ?? {}).flat()) {
      extension.events.add(`onView:${view?.id}`);
    }
    for (const definition of [manifest.contributes?.taskDefinitions ?? []].flat()) {
      extension.events.add(`onTaskType:${definition?.type}`);
    }
    for (const editor of [manifest.contributes?.customEditors ?? []].flat()) {
      extension.events.add(`onCustomEditor:${editor?.viewType}`);
    }
    // As in VS Code, a debugger it defines is reason enough to start it for its type.
    for (const debuggerOf of [manifest.contributes?.debuggers ?? []].flat()) {
      const defines = debuggerOf?.label || debuggerOf?.program || debuggerOf?.runtime;
      if (typeof debuggerOf?.type !== "string" || debuggerOf.type === "*" || !defines) continue;
      extension.events.add(`onDebugResolve:${debuggerOf.type}`);
      extension.events.add(`onDebugDynamicConfigurations:${debuggerOf.type}`);
    }
    extension.told = {
      id: `${manifest.publisher}.${manifest.name}`,
      extensionUri: Uri.file(folder),
      extensionPath: folder,
      extensionKind: 1,
      packageJSON: manifest,
      get isActive() {
        return extension.isActive;
      },
      get exports() {
        return extension.exports;
      },
      activate: () => this.start(extension),
    };
    this.settings.declare(manifest.contributes?.configuration);
    this.extensions.set(id, extension);
  },

  /** Starts the extensions that wait for `event`; done when they are. */
  async activate(event) {
    const kind = event.split(":", 1)[0];
    const waiting = [...this.extensions.values()].filter(
      ({ events }) =>
        events.has(event) ||
        (event === "onStartupFinished" && events.has("*")) ||
        (kind === "onLanguage" && events.has("onLanguage")),
    );
    await Promise.all(waiting.map((extension) => this.start(extension).catch(() => {})));
  },

  start(extension, from = []) {
    extension.active ??= this.load(extension, from).catch((error) => {
      extension.problem = String(error?.message ?? error);
      this.failed(extension, error);
      this.notify("knurl/failed", { extension: extension.id, reason: extension.problem });
      throw error;
    });
    return extension.active;
  },

  async load(extension, from) {
    // The ones it builds on come first. Two that need each other don't wait for ever.
    for (const id of extension.manifest.extensionDependencies ?? []) {
      const other = this.extensions.get(id.toLowerCase());
      if (!other) throw new Error(`it needs the extension ${id}`);
      if (!from.includes(other)) await this.start(other, [...from, extension]);
    }
    const started = performance.now();
    extension.api = createApi(this, extension);
    const main = path.join(extension.folder, extension.manifest.main);
    const program = await this.program(main, extension.manifest);
    const context = this.context(extension);
    extension.context = context;
    extension.deactivate = program.deactivate;
    if (typeof program.activate === "function") {
      extension.exports = await program.activate(context);
    } else extension.exports = program;
    extension.isActive = true;
    const took = Math.round(performance.now() - started);
    this.output("Extensions", [`${extension.name} started in ${took} ms.`]);
    return extension.exports;
  },

  async program(main, manifest) {
    const file = [main, `${main}.js`, `${main}.cjs`, `${main}.mjs`, path.join(main, "index.js")].find(
      (one) => fs.statSync(one, { throwIfNoEntry: false })?.isFile(),
    );
    if (!file) throw new Error("its program is missing");
    if (file.endsWith(".mjs") || (manifest.type === "module" && !file.endsWith(".cjs"))) {
      return import(require("node:url").pathToFileURL(file).href);
    }
    return Module.createRequire(file)(file);
  },

  context(extension) {
    const { folder, storage, id } = extension;
    const project = createHash("sha256").update(this.root ?? "").digest("hex").slice(0, 16);
    const [global, workspace, logs] = ["global", path.join("projects", project), "logs"].map((part) => {
      const place = path.join(storage, part);
      // Extensions are told to make them, and many forget.
      fs.mkdirSync(place, { recursive: true });
      return place;
    });
    const secret = (op, key, value) => this.request("knurl/secret", { extension: id, op, key, value });
    const secrets = new EventEmitter();
    const inherit = Object.assign(() => inherit, { persistent: true });
    return {
      subscriptions: [],
      extension: extension.told,
      extensionPath: folder,
      extensionUri: Uri.file(folder),
      extensionMode: 1,
      asAbsolutePath: (file) => path.join(folder, file),
      globalState: new Memento(path.join(storage, "global.json")),
      workspaceState: new Memento(path.join(storage, "projects", `${project}.json`)),
      globalStoragePath: global,
      globalStorageUri: Uri.file(global),
      storagePath: workspace,
      storageUri: Uri.file(workspace),
      logPath: logs,
      logUri: Uri.file(logs),
      secrets: {
        get: async (key) => (await secret("get", key)) ?? undefined,
        store: async (key, value) => {
          await secret("set", key, value);
          secrets.fire({ key });
        },
        delete: async (key) => {
          await secret("delete", key);
          secrets.fire({ key });
        },
        onDidChange: secrets.event,
      },
      environmentVariableCollection: {
        persistent: true,
        replace() {},
        append() {},
        prepend() {},
        get: () => undefined,
        forEach() {},
        delete() {},
        clear() {},
        getScoped: inherit,
      },
      languageModelAccessInformation: { onDidChange: () => new Disposable(() => {}), canSendRequest: () => false },
    };
  },

  async end() {
    // First: the editor may not wait for the farewells.
    Memento.writeAll();
    const farewells = [...this.extensions.values()]
      .filter((extension) => extension.isActive)
      .map(async (extension) => {
        await extension.deactivate?.();
        for (const one of extension.context.subscriptions) one?.dispose?.();
      });
    const late = new Promise((resolve) => setTimeout(resolve, FAREWELL));
    await Promise.race([Promise.allSettled(farewells), late]);
    Memento.writeAll();
  },
};
host.languages = new Languages(host);
host.terminals = new Terminals(host);
host.views = new Views(host);
host.pages = new Pages(host);
host.custom = new CustomEditors(host);
host.tasks = new Tasks(host);
host.debug = new Debug(host);
EventEmitter.failed = (error) => host.failed(host.caller(), error);

// ------------------------------------------------------------------- `require("vscode")`

const extensionOf = (file) =>
  [...host.extensions.values()].find((one) => file?.startsWith(one.folder + path.sep));
const load = Module._load;
Module._load = function (request, parent, ...rest) {
  if (request !== "vscode") return load.call(this, request, parent, ...rest);
  const extension = extensionOf(parent?.filename);
  if (!extension?.api) throw new Error("Cannot find module 'vscode'");
  return extension.api;
};
// The same for programs written as modules.
const shared = Symbol.for("knurl.vscode");
globalThis[shared] = (id) => host.extensions.get(id)?.api;
Module.registerHooks?.({
  resolve(request, context, next) {
    if (request !== "vscode" || !context.conditions?.includes("import")) return next(request, context);
    const from = context.parentURL?.startsWith("file:") && require("node:url").fileURLToPath(context.parentURL);
    return { url: `vscode:${extensionOf(from || undefined)?.id}`, shortCircuit: true };
  },
  load(url, context, next) {
    if (!url.startsWith("vscode:")) return next(url, context);
    const id = JSON.stringify(url.slice(7));
    const names = Object.keys(host.extensions.get(url.slice(7))?.api ?? {});
    const source = [
      `const api = globalThis[Symbol.for("knurl.vscode")](${id});`,
      "export default api;",
      ...names.map((name) => `export const ${name} = api.${name};`),
    ];
    return { format: "module", source: source.join("\n"), shortCircuit: true };
  },
});

// ------------------------------------------------------------------------------- limits

/** Node.js refuses these by itself; this says which extension wanted it. */
function limit(temporary) {
  for (const name of Object.keys(process.env)) if (!HARMLESS.test(name)) delete process.env[name];
  // Where `os.tmpdir()` leads: the one place for such files it may write to.
  for (const name of ["TEMP", "TMP", "TMPDIR"]) process.env[name] = temporary;
  for (const name of ["exec", "execFile", "execFileSync", "execSync", "fork", "spawn", "spawnSync"]) {
    childProcess[name] = () => {
      const extension = host.caller();
      host.denied(extension, "start other programs");
      const error = new Error("this extension may not start other programs");
      throw Object.assign(error, { code: "EACCES", syscall: "spawn" });
    };
  }
  Module.syncBuiltinESMExports();
}

// -------------------------------------------------------------------------- the messages

/** What the editor says of the one in front. */
function takeEditor({ active, visible }) {
  const document = active && host.opened(active.uri);
  const editor = document && host.editor(document);
  const { moved, scrolled, styled } = editor?.update(active) ?? {};
  const before = host.active;
  host.active = editor;
  const shown = visible.map((uri) => host.opened(uri)).filter(Boolean);
  const editors = [...new Set(shown)].map((one) => host.editor(one));
  const others = editors.length !== host.visible.length || editors.some((e, i) => e !== host.visible[i]);
  if (others) {
    host.visible = editors;
    host.events.visible.fire(editors);
  }
  if (before !== editor) host.events.active.fire(editor);
  if (!editor) return;
  if (moved) host.events.selection.fire({ textEditor: editor, selections: editor.selections, kind: undefined });
  if (scrolled) host.events.scrolled.fire({ textEditor: editor, visibleRanges: editor.visibleRanges });
  if (styled) host.events.styled.fire({ textEditor: editor, options: editor.options });
}

const connection = new Connection(process.stdin, write, {
  initialize({ initializationOptions: options }) {
    host.root = options.root;
    host.full = options.full;
    host.dark = options.dark;
    host.noPages = options.noPages;
    host.settings.set(options.settings);
    if (!host.full) limit(options.temporary);
    for (const extension of options.extensions) {
      try {
        host.add(extension);
      } catch (error) {
        host.failed({ name: extension.id }, error);
      }
    }
    return {
      capabilities: {
        positionEncoding: "utf-16",
        textDocumentSync: { openClose: true, change: 2, save: true },
      },
    };
  },
  async shutdown() {
    await host.end();
  },
  exit: () => process.exit(0),
  "knurl/ping": () => true,
  async "knurl/activate"({ events }) {
    for (const event of events) await host.activate(event);
  },
  "knurl/editor": takeEditor,
  "knurl/theme"({ dark }) {
    host.dark = dark;
  },
  async "knurl/run"({ command, uri, view, item, args }) {
    await host.activate(`onCommand:${command}`);
    const own = host.commands.get(command);
    if (!own) throw new Error("the extension has not registered this command");
    try {
      // Chosen in the palette it gets none, as in VS Code: some commands take one that
      // means something else than the file.
      const given = [];
      if (uri) given.push(Uri.parse(uri), [Uri.parse(uri)]);
      if (item) {
        const element = host.views.element(view, item);
        if (element === undefined) throw new Error("this item is not there any more");
        given.push(element);
      }
      // From a `command:` link: plain JSON values, as in VS Code.
      if (Array.isArray(args)) given.push(...args);
      await own.call(...given);
    } catch (error) {
      host.failed(own.extension, error);
      throw error;
    }
  },
  "knurl/viewItems": ({ view, item }) => host.views.children(view, item),
  "knurl/viewDid": ({ view, what, item }) => host.views.did(view, what, item),
  "knurl/pageSaid": (message) => host.pages.said(message),
  "knurl/pageDid": (what) => host.pages.did(what),
  "knurl/revivePage": (asked) => host.pages.revive(asked),
  "knurl/customEditor": (asked) => host.custom.kind(asked),
  "knurl/openCustomEditor": (asked) => host.custom.openEditor(asked),
  "knurl/customDo": (asked) => host.custom.do(asked),
  "knurl/terminalClosed": (gone) => host.terminals.gone(gone),
  "knurl/terminalInput": (typed) => host.terminals.typed(typed),
  "knurl/terminalResized": (size) => host.terminals.resized(size),
  async "knurl/clickStatus"({ id }) {
    const command = host.status.get(id)?.about.command;
    if (!command) return;
    const { command: name, arguments: given = [] } =
      typeof command === "string" ? { command } : command;
    const { extension } = host.status.get(id);
    await extension.api.commands.executeCommand(name, ...given);
  },
  async "workspace/executeCommand"({ command, arguments: [id] }) {
    const own = command === RUN && host.languages.commandOf(id);
    if (!own) throw new Error("this action is not known any more");
    await own.extension.api.commands.executeCommand(own.command, ...own.given);
  },
  "workspace/didChangeConfiguration"({ settings }) {
    host.events.settings.fire(host.settings.replace(settings));
  },
  "workspace/didChangeWatchedFiles"({ changes }) {
    if (!host.watchers.size) return;
    for (const { uri: address } of changes) {
      const uri = Uri.parse(address);
      const wanted = [...host.watchers].filter((w) => matches(w.pattern, uri.fsPath, host.root));
      if (!wanted.length) continue;
      const stat = fs.statSync(uri.fsPath, { throwIfNoEntry: false });
      const kind = !stat ? "deleted" : Date.now() - stat.birthtimeMs < 2000 ? "created" : "changed";
      for (const watcher of wanted) watcher[kind].fire(uri);
    }
  },
  "textDocument/didOpen"({ textDocument }) {
    const save = (document) => connection.request("knurl/save", { uri: document.address });
    const document = new TextDocument(textDocument, save);
    host.documents.set(String(document.uri), document);
    host.notify("knurl/offers", { documents: [host.offers(document)] });
    host.events.opened.fire(document);
    host.activate(`onLanguage:${document.languageId}`);
  },
  "textDocument/didChange"({ textDocument, contentChanges }) {
    const document = host.opened(textDocument.uri);
    if (!document) return;
    const told = host.events.changed.listeners.size > 0;
    const changes = contentChanges.map((change) => document.change(change, told));
    document.version = textDocument.version;
    document.isDirty = true;
    if (told) host.events.changed.fire({ document, contentChanges: changes, reason: undefined });
  },
  "textDocument/didSave"({ textDocument }) {
    const document = host.opened(textDocument.uri);
    if (!document) return;
    document.isDirty = false;
    host.events.saved.fire(document);
  },
  "textDocument/didClose"({ textDocument }) {
    const document = host.opened(textDocument.uri);
    if (!document) return;
    host.documents.delete(String(document.uri));
    document.isClosed = true;
    const editor = host.editors.get(document);
    host.editors.delete(document);
    if (editor && host.active === editor) host.active = undefined;
    host.visible = host.visible.filter((one) => one !== editor);
    host.events.closed.fire(document);
  },
  ...host.languages.handlers(),
  ...host.tasks.handlers(),
  ...host.debug.handlers(),
});

process.on("uncaughtException", (error) => host.failed(undefined, error));
process.on("unhandledRejection", (error) => {
  if (error?.name !== "Canceled") host.failed(undefined, error);
});
// The editor is gone: nobody is left to work for.
process.stdin.on("end", () => host.end().finally(() => process.exit(0)));
