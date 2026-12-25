// The `vscode` module, made for each extension: what it can do here, written from the
// public documentation. What Knurl does not have is said once per extension, instead
// of failing in silence.
"use strict";

const fs = require("node:fs");
const path = require("node:path");
const types = require("./types.cjs");
const { matches, slashes } = require("./glob.cjs");
const { DecorationType } = require("./editors.cjs");

const { CancellationTokenSource, Disposable, EventEmitter, FileSystemError, Uri } = types;
const { FileType, StatusBarAlignment } = types;

const nothing = () => new Disposable(() => {});
/** An event that never happens here. */
const never = () => nothing();
/** Files looked at by one `findFiles`. */
const MOST_FILES = 200_000;

/** What extensions ask for that Knurl does not have, in words for the user. */
const MISSING = {
  registerUriHandler: "being opened from the browser",
  registerFileDecorationProvider: "marks on files in the Explorer",
  registerTerminalLinkProvider: "links in the terminal",
  registerTerminalProfileProvider: "kinds of terminals",
  registerColorProvider: "color swatches",
  registerDocumentLinkProvider: "links in files",
  registerFoldingRangeProvider: "its own folding (Knurl has its own)",
  registerDocumentSemanticTokensProvider: "its own code colors (Knurl has its own)",
  registerDocumentRangeSemanticTokensProvider: "its own code colors (Knurl has its own)",
  registerOnTypeFormattingEditProvider: "changing the text as you type",
  registerInlineCompletionItemProvider: "suggestions written after the cursor",
  registerTextDocumentContentProvider: "files that are not on the disk",
  registerFileSystemProvider: "files that are not on the disk",
  registerDebugAdapterTrackerFactory: "watching what its debugger says",
  registerAuthenticationProvider: "signing in",
  getSession: "signing in",
  createSourceControl: "source control",
  createTestController: "tests",
  createCommentController: "comments",
  createChatParticipant: "chat",
};
/** Those the extension cannot go on without: they fail, the others are left out. */
const FAILS = /^(getSession|execute|select|open)/;

/** Editor commands an extension may run. Nothing that starts programs or reaches settings. */
const ALLOWED =
  /^(editor\.(action|fold|unfold|toggleFold)|cursor|undo$|redo$|actions\.find|workbench\.action\.(files\.save|openSettingsJson$|closeActiveEditor$|navigate|showCommands$|output)|workbench\.view\.)/;

/** An object with `real`, and for what else is asked an answer that fits its name. */
function withStubs(real, extension, host) {
  const made = new Map();
  return new Proxy(real, {
    get(target, key) {
      if (key in target || typeof key !== "string") return target[key];
      if (made.has(key)) return made.get(key);
      let stub;
      if (/^on(Did|Will)/.test(key)) stub = never;
      else if (FAILS.test(key)) {
        stub = () => {
          const what = MISSING[key] ?? key;
          host.missing(extension, what);
          return Promise.reject(new Error(`Knurl does not have ${what}`));
        };
      } else if (/^(register|create)/.test(key)) {
        stub = () => {
          host.missing(extension, MISSING[key] ?? key);
          return standIn();
        };
      }
      made.set(key, stub);
      return stub;
    },
  });
}
/** Takes any use without doing anything: what a view or a controller would be. */
const standIn = () =>
  new Proxy(function () {}, {
    get: (target, key) => {
      if (key === "then" || typeof key === "symbol") return undefined;
      if (key === "visible" || key === "active") return false;
      if (key === "selection") return [];
      if (/^onDid/.test(key)) return never;
      if (key === "dispose" || key === "reveal") return async () => {};
      return key in target && key !== "name" ? target[key] : standIn();
    },
    set: () => true,
    apply: () => standIn(),
  });

/** `$(sync~spin) Working` as text: icons with a letter that looks alike stay. */
const SYMBOLS = {
  alert: "⚠", warning: "⚠", check: "✓", pass: "✓", close: "✗", error: "✗", x: "✗", sync: "↻",
  refresh: "↻", loading: "…", info: "ⓘ", bell: "•", star: "★", clock: "◷", arrow: "→",
};
const plain = (text) =>
  String(text ?? "").replace(/\$\(([a-z]+)[\w-]*(~\w+)?\)\s*/gi, (_, name) => {
    const symbol = SYMBOLS[name.toLowerCase()];
    return symbol ? `${symbol} ` : "";
  });

class StatusItem {
  constructor(host, extension, id, alignment, priority) {
    Object.assign(this, { host, extension, id, alignment, priority });
    this.about = { text: "" };
    this.visible = false;
    this.key = host.nextStatus++;
    for (const name of ["text", "tooltip", "command", "color", "backgroundColor", "name"]) {
      Object.defineProperty(this, name, {
        get: () => this.about[name],
        set: (value) => {
          if (this.about[name] === value) return;
          this.about[name] = value;
          if (this.visible) host.statusChanged();
        },
      });
    }
  }
  show() {
    if (this.visible) return;
    this.visible = true;
    this.host.status.set(this.key, this);
    this.host.statusChanged();
  }
  hide() {
    if (!this.visible) return;
    this.visible = false;
    this.host.status.delete(this.key);
    this.host.statusChanged();
  }
  dispose() {
    this.hide();
  }
  told() {
    const text = plain(this.about.text).trim();
    const tooltip = this.about.tooltip?.value ?? this.about.tooltip;
    return {
      id: this.key,
      text: text || (this.about.text ? this.extension.name : ""),
      tooltip: plain(tooltip ?? this.about.name ?? this.extension.name),
      click: !!this.about.command,
      left: this.alignment !== StatusBarAlignment.Right,
      priority: this.priority ?? 0,
    };
  }
}

class OutputChannel {
  constructor(host, name, languageId) {
    this.host = host;
    this.name = name;
    this.languageId = languageId;
    this.rest = "";
    this.logLevel = 3;
    this.onDidChangeLogLevel = never;
    for (const level of ["trace", "debug", "info", "warn", "error"]) {
      this[level] = (message, ...more) => {
        if (level === "trace" || level === "debug") return;
        const words = [message, ...more].map((one) => host.words(one)).join(" ");
        this.appendLine(`[${level}] ${words}`);
      };
    }
  }
  append(text) {
    const lines = (this.rest + text).split("\n");
    this.rest = lines.pop();
    // Something that never ends its line still has to come out.
    if (this.rest.length > 10_000) {
      lines.push(this.rest);
      this.rest = "";
    }
    if (lines.length) this.host.output(this.name, lines);
  }
  appendLine(text) {
    this.append(`${text}\n`);
  }
  replace(text) {
    this.append(text);
  }
  clear() {}
  show() {
    this.host.notify("knurl/showOutput", { channel: this.name });
  }
  hide() {}
  dispose() {}
}

/** Messages, choices and questions. */
function questions(host, extension) {
  const message = (severity) => async (text, ...rest) => {
    const options = rest.length && isOptions(rest[0]) ? rest.shift() : {};
    const items = rest.flat().filter((item) => item !== undefined);
    const answer = await host.request("knurl/message", {
      extension: extension.name,
      severity,
      text: String(text),
      detail: options.detail,
      modal: !!options.modal,
      buttons: items.map((item) => (typeof item === "string" ? item : item.title)),
    });
    return items[answer ?? -1];
  };
  const isOptions = (one) => one && typeof one === "object" && one.title === undefined;

  const pick = async (given, options = {}, token) => {
    const items = (await given).filter((item) => item.kind !== -1);
    if (token?.isCancellationRequested) return undefined;
    const many = !!options.canPickMany;
    const answer = await host.request("knurl/pick", {
      extension: extension.name,
      title: options.placeHolder ?? options.title,
      many,
      items: items.map((item) =>
        typeof item === "string"
          ? { label: plain(item) }
          : {
              label: plain(item.label),
              detail: plain([item.description, item.detail].filter(Boolean).join("  ")),
              picked: many && !!item.picked,
            },
      ),
    });
    return many ? answer?.map((index) => items[index]) : items[answer ?? -1];
  };

  const input = async (options = {}, token) => {
    let { value, prompt } = options;
    while (!token?.isCancellationRequested) {
      const typed = await host.request("knurl/input", {
        extension: extension.name,
        prompt: prompt ?? options.title ?? options.placeHolder,
        value,
        password: !!options.password,
      });
      if (typeof typed !== "string") return undefined;
      const wrong = await options.validateInput?.(typed);
      const words = typeof wrong === "string" ? wrong : wrong?.message;
      if (!words || wrong.severity < 3) return typed;
      // Asked again, with what is wrong in place of the question.
      [value, prompt] = [typed, words];
    }
    return undefined;
  };

  /** Files that are there, or the name for a new one. */
  const files = async (options = {}) => {
    const chosen = await host.request("knurl/chooseFiles", {
      extension: extension.name,
      title: options.title ?? options.openLabel,
      folders: !!options.canSelectFolders,
      files: options.canSelectFiles ?? !options.canSelectFolders,
      many: !!options.canSelectMany,
    });
    return chosen?.length ? chosen.map((file) => Uri.file(file)) : undefined;
  };
  const newFile = async (options = {}) => {
    const chosen = await host.request("knurl/chooseNewFile", {
      extension: extension.name,
      start: options.defaultUri?.fsPath,
    });
    return chosen ? Uri.file(chosen) : undefined;
  };

  /** The boxes an extension fills in by itself. */
  const box = (ask, more) => {
    const [accept, hide, value, selection, active] = Array.from({ length: 5 }, () => new EventEmitter());
    const own = {
      value: "",
      items: [],
      selectedItems: [],
      activeItems: [],
      buttons: [],
      enabled: true,
      busy: false,
      onDidAccept: accept.event,
      onDidHide: hide.event,
      onDidChangeValue: value.event,
      onDidChangeSelection: selection.event,
      onDidChangeActive: active.event,
      onDidTriggerButton: never,
      onDidTriggerItemButton: never,
      show: () => {
        // What is set right after it is shown counts too.
        setImmediate(async () => {
          const answer = await ask(own).catch(() => undefined);
          if (answer !== undefined) {
            more(own, answer, { value, selection });
            accept.fire();
          }
          hide.fire();
        });
      },
      hide: () => {},
      dispose: () => {},
    };
    return own;
  };
  return {
    showInformationMessage: message("info"),
    showWarningMessage: message("warning"),
    showErrorMessage: message("error"),
    showQuickPick: pick,
    showInputBox: input,
    showOpenDialog: files,
    showSaveDialog: newFile,
    createQuickPick: () =>
      box(
        (own) => {
          const many = own.canSelectMany;
          const items = many
            ? own.items.map((item) => ({ ...item, picked: own.selectedItems.includes(item) }))
            : own.items;
          return pick(items.map((item, i) => ({ ...item, own: own.items[i] })), {
            canPickMany: many,
            placeHolder: own.placeholder ?? own.title,
          });
        },
        (own, chosen, { selection }) => {
          // As the extension made them: some compare them with their own.
          own.selectedItems = own.activeItems = [chosen].flat().map((item) => item.own);
          selection.fire(own.selectedItems);
        },
      ),
    createInputBox: () =>
      box(
        (own) => input({ ...own, prompt: own.prompt ?? own.title, placeHolder: own.placeholder }),
        (own, typed, { value }) => {
          own.value = typed;
          value.fire(typed);
        },
      ),
  };
}

function windowApi(host, extension) {
  const { events } = host;
  const real = {
    ...questions(host, extension),
    ...host.views.api(extension),
    ...host.pages.api(extension),
    ...host.custom.api(extension),
    get activeTextEditor() {
      return host.active;
    },
    get visibleTextEditors() {
      return host.visible;
    },
    get activeColorTheme() {
      return { kind: host.dark ? 2 : 1 };
    },
    state: { focused: true, active: true },
    tabGroups: {
      all: [],
      activeTabGroup: { tabs: [], isActive: true, viewColumn: 1 },
      onDidChangeTabs: never,
      onDidChangeTabGroups: never,
      close: async () => false,
    },
    onDidChangeActiveTextEditor: events.active.event,
    onDidChangeVisibleTextEditors: events.visible.event,
    onDidChangeTextEditorSelection: events.selection.event,
    onDidChangeTextEditorVisibleRanges: events.scrolled.event,
    onDidChangeTextEditorOptions: events.styled.event,
    createTextEditorDecorationType: (options) => new DecorationType(options, host),
    createOutputChannel: (name, options) =>
      new OutputChannel(host, String(name), typeof options === "string" ? options : undefined),
    createStatusBarItem: (...given) => {
      const id = typeof given[0] === "string" ? given.shift() : extension.id;
      const [alignment, priority] = given;
      return new StatusItem(host, extension, id, alignment ?? StatusBarAlignment.Left, priority);
    },
    setStatusBarMessage: (text, until) => {
      const item = new StatusItem(host, extension, "message", StatusBarAlignment.Left, 0);
      item.text = text;
      item.show();
      const hide = () => item.dispose();
      if (typeof until === "number") setTimeout(hide, until).unref();
      else until?.then?.(hide, hide);
      return new Disposable(hide);
    },
    withProgress: async (options, task) => {
      const item = new StatusItem(host, extension, "progress", StatusBarAlignment.Left, 0);
      const source = new CancellationTokenSource();
      let done = 0;
      let message = "";
      const say = () => {
        const words = [options.title, message].filter(Boolean).join(": ");
        item.text = `${words || extension.name}…${done ? ` ${Math.round(Math.min(done, 100))}%` : ""}`;
      };
      say();
      // Most is over before anyone could read it.
      const soon = setTimeout(() => item.show(), 150);
      const report = (now) => {
        done += now.increment ?? 0;
        message = now.message ?? message;
        say();
      };
      try {
        return await task({ report }, source.token);
      } finally {
        clearTimeout(soon);
        item.dispose();
      }
    },
    showTextDocument: async (what, options) => {
      const uri = what.uri ?? what;
      const place = options?.selection ?? undefined;
      await host.request("knurl/open", {
        uri: String(uri),
        selection: place && [place.start.line, place.start.character, place.end.line, place.end.character],
      });
      const document = await host.whenOpen(uri);
      return host.editor(document);
    },
  };
  Object.defineProperties(real, Object.getOwnPropertyDescriptors(host.terminals.api(extension)));
  return withStubs(real, extension, host);
}

/** Files, by the API's own functions. Changing any but its own needs full access. */
function files(host, extension) {
  const at = (uri) => {
    if (uri.scheme !== "file") throw FileSystemError.Unavailable(uri);
    return uri.fsPath;
  };
  const kind = (entry) =>
    (entry.isDirectory() ? FileType.Directory : entry.isFile() ? FileType.File : FileType.Unknown) |
    (entry.isSymbolicLink() ? FileType.SymbolicLink : 0);
  const safe = (work) => async (uri, ...rest) => {
    try {
      return await work(uri, ...rest);
    } catch (error) {
      if (error.code === "ERR_ACCESS_DENIED") host.denied(extension, "change files");
      throw FileSystemError.of(error, uri);
    }
  };
  const { promises } = fs;
  return {
    stat: safe(async (uri) => {
      const { size, ctimeMs, mtimeMs, ...found } = await promises.stat(at(uri)).then((stat) => ({
        size: stat.size,
        ctimeMs: stat.birthtimeMs,
        mtimeMs: stat.mtimeMs,
        type: kind(stat),
      }));
      return { ...found, size, ctime: ctimeMs, mtime: mtimeMs };
    }),
    readFile: safe(async (uri) => new Uint8Array(await promises.readFile(at(uri)))),
    readDirectory: safe(async (uri) => {
      const entries = await promises.readdir(at(uri), { withFileTypes: true });
      return entries.map((entry) => [entry.name, kind(entry)]);
    }),
    createDirectory: safe((uri) => promises.mkdir(at(uri), { recursive: true }).then(() => {})),
    writeFile: safe(async (uri, bytes) => {
      // Saving its own document, which the user asked for, needs no full access.
      const saving = !host.full && host.custom.saving(extension, at(uri));
      if (saving) return host.custom.write(saving, bytes);
      await promises.mkdir(path.dirname(at(uri)), { recursive: true });
      await promises.writeFile(at(uri), bytes);
    }),
    delete: safe((uri, options) => promises.rm(at(uri), { recursive: !!options?.recursive })),
    rename: safe(async (from, to, options) => {
      if (!options?.overwrite && fs.existsSync(at(to))) throw FileSystemError.FileExists(to);
      await promises.rename(at(from), at(to));
    }),
    copy: safe((from, to, options) =>
      promises.cp(at(from), at(to), { recursive: true, force: !!options?.overwrite, errorOnExist: true }),
    ),
    isWritableFileSystem: (scheme) => (scheme === "file" ? host.full : undefined),
  };
}

async function findFiles(host, include, exclude, most = Infinity, token) {
  const base = include?.baseUri?.fsPath ?? host.root;
  if (!base) return [];
  const hidden = exclude === null ? {} : (host.settings.get("files.exclude") ?? {});
  const without = Object.keys(hidden).filter((glob) => hidden[glob] === true);
  if (exclude) without.push(exclude);
  const found = [];
  // Taken in order by an index: `shift()` would move every folder left each time.
  const folders = [base];
  let next = 0;
  let looked = 0;
  while (next < folders.length && found.length < most && !token?.isCancellationRequested) {
    const folder = folders[next++];
    // A folder that can't be read is left out, as in a search.
    const entries = await fs.promises.readdir(folder, { withFileTypes: true }).catch(() => []);
    for (const entry of entries) {
      const file = path.join(folder, entry.name);
      if (++looked > MOST_FILES) return found;
      if (without.some((glob) => matches(glob, file, host.root))) continue;
      if (entry.isDirectory()) folders.push(file);
      else if (found.length < most && matches(include, file, host.root)) found.push(Uri.file(file));
    }
  }
  return found;
}

function workspaceApi(host, extension) {
  const { events } = host;
  const folder = host.root && { uri: Uri.file(host.root), name: path.basename(host.root), index: 0 };
  const inside = (uri) => {
    const way = folder && path.relative(host.root, uri.fsPath);
    return way !== undefined && !way.startsWith("..") && !path.isAbsolute(way);
  };
  const real = {
    name: folder?.name,
    rootPath: host.root,
    workspaceFile: undefined,
    workspaceFolders: folder && [folder],
    isTrusted: true,
    fs: files(host, extension),
    notebookDocuments: [],
    get textDocuments() {
      return [...host.documents.values()];
    },
    onDidOpenTextDocument: events.opened.event,
    onDidCloseTextDocument: events.closed.event,
    onDidChangeTextDocument: events.changed.event,
    onDidSaveTextDocument: events.saved.event,
    onDidChangeConfiguration: events.settings.event,
    onWillSaveTextDocument: (...given) => {
      host.missing(extension, "changing files as they are saved");
      return never(...given);
    },
    getWorkspaceFolder: (uri) => (uri.scheme === "file" && inside(uri) ? folder : undefined),
    asRelativePath: (what) => {
      const file = typeof what === "string" ? what : what.fsPath;
      const uri = Uri.file(file);
      return path.isAbsolute(file) && inside(uri) ? slashes(path.relative(host.root, file)) : file;
    },
    getConfiguration: (section, scope) => {
      const uri = scope?.uri ?? scope;
      const document = uri instanceof Uri ? host.opened(String(uri)) : undefined;
      const language = scope?.languageId ?? document?.languageId;
      return host.settings.section(section, language, (key, value) =>
        host.request("knurl/configure", { extension: extension.id, key, value: value ?? null }),
      );
    },
    applyEdit: (edit) => host.applyEdit(edit),
    findFiles: (include, exclude, most, token) =>
      findFiles(host, include, exclude, most ?? undefined, token),
    openTextDocument: async (what) => {
      if (what === undefined || (typeof what === "object" && !(what instanceof Uri))) {
        host.missing(extension, "opening new files that have no name yet");
        throw new Error("Knurl lets extensions open files on the disk only");
      }
      return host.read(typeof what === "string" ? Uri.file(what) : what);
    },
    save: async (uri) => ((await host.opened(String(uri))?.save()) ? uri : undefined),
    saveAll: () => host.request("knurl/saveAll"),
    updateWorkspaceFolders: () => false,
    createFileSystemWatcher: (pattern, noCreate, noChange, noDelete) => {
      const watcher = {
        pattern,
        created: new EventEmitter(),
        changed: new EventEmitter(),
        deleted: new EventEmitter(),
      };
      host.watchers.add(watcher);
      return {
        ignoreCreateEvents: !!noCreate,
        ignoreChangeEvents: !!noChange,
        ignoreDeleteEvents: !!noDelete,
        onDidCreate: noCreate ? never : watcher.created.event,
        onDidChange: noChange ? never : watcher.changed.event,
        onDidDelete: noDelete ? never : watcher.deleted.event,
        dispose: () => host.watchers.delete(watcher),
      };
    },
  };
  return withStubs(real, extension, host);
}

function commandsApi(host, extension) {
  const register = (id, call) => {
    if (host.commands.has(id)) throw new Error(`command '${id}' already exists`);
    host.commands.set(id, { extension, call });
    return new Disposable(() => host.commands.delete(id));
  };
  return {
    registerCommand: (id, call, self) => register(id, self ? call.bind(self) : call),
    registerTextEditorCommand: (id, call, self) =>
      register(id, async (...given) => {
        const editor = host.active;
        // The edits are collected while the command runs, and made together.
        if (editor) await editor.edit((builder) => call.call(self, editor, builder, ...given));
      }),
    executeCommand: async (id, ...given) => {
      if (id === "setContext") return host.setContext(...given);
      await host.activate(`onCommand:${id}`);
      const own = host.commands.get(id);
      if (own) return own.call(...given);
      const view = host.views.named(id);
      if (view) return host.request("knurl/showView", { view });
      if (id === "vscode.open") return host.openLink(extension, given[0]);
      if (!ALLOWED.test(id)) throw new Error(`command '${id}' not found`);
      return host.request("knurl/command", { command: id });
    },
    getCommands: async (hideInternal) =>
      [...host.commands.keys()].filter((id) => !hideInternal || !id.startsWith("_")),
  };
}

function translate(bundle, message, given) {
  let args = given;
  let key = message;
  if (typeof message === "object") {
    const comment = message.comment && [message.comment].flat().join("");
    key = comment ? `${message.message}/${comment}` : message.message;
    args = [message.args ?? []];
  }
  const values = args.length === 1 && typeof args[0] === "object" ? args[0] : args;
  const text = bundle?.[key] ?? (typeof message === "object" ? message.message : message);
  return text.replace(/\{([^}]+)\}/g, (all, name) => values[name] ?? all);
}

/** The module for one extension. */
function createApi(host, extension) {
  const empty = (more = {}) => withStubs(more, extension, host);
  const others = () => [...host.extensions.values()].map((one) => one.told);
  const api = {
    ...types,
    version: "1.107.0",
    window: windowApi(host, extension),
    workspace: workspaceApi(host, extension),
    languages: withStubs(host.languages.api(extension), extension, host),
    commands: commandsApi(host, extension),
    env: {
      appName: "Knurl",
      appHost: "desktop",
      appRoot: "",
      uriScheme: "knurl",
      language: "en",
      machineId: "knurl",
      sessionId: `knurl-${process.pid}`,
      shell: "",
      uiKind: 1,
      remoteName: undefined,
      isNewAppInstall: false,
      isTelemetryEnabled: false,
      logLevel: 3,
      onDidChangeTelemetryEnabled: never,
      onDidChangeShell: never,
      onDidChangeLogLevel: never,
      createTelemetryLogger: () => ({
        logUsage() {},
        logError() {},
        dispose() {},
        isUsageEnabled: false,
        isErrorsEnabled: false,
        onDidChangeEnableStates: never,
      }),
      clipboard: {
        writeText: (text) => host.request("knurl/copy", { text: String(text) }),
        readText: async () => {
          host.missing(extension, "reading the clipboard");
          return "";
        },
      },
      openExternal: (uri) => host.openLink(extension, uri),
      asExternalUri: async (uri) => uri,
    },
    extensions: {
      get all() {
        return others();
      },
      getExtension: (id) => host.extensions.get(String(id).toLowerCase())?.told,
      onDidChange: never,
    },
    l10n: {
      bundle: undefined,
      uri: undefined,
      t: (message, ...given) => translate(undefined, message, given),
    },
    debug: empty(host.debug.api(extension)),
    tasks: empty(host.tasks.api(extension)),
    scm: empty({ inputBox: { value: "" } }),
    authentication: empty({ getAccounts: async () => [] }),
    comments: empty(),
    tests: empty(),
    notebooks: empty(),
    chat: empty(),
    lm: empty({ tools: [], selectChatModels: async () => [] }),
  };
  return Object.freeze(api);
}

module.exports = { ALLOWED, createApi };
