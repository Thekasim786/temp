// Debuggers of extensions (ADR-045). The editor's own debugger runs every session: an
// extension says how a configuration is completed and which adapter serves its type, and
// hears of the sessions. An adapter it names starts in the editor, with an argument list,
// and only for an extension with full access. An adapter written in JavaScript (inline)
// runs here, its messages passed on to the editor.
"use strict";

const path = require("node:path");
const types = require("./types.cjs");

const { Disposable, EventEmitter, Location, Position, SourceBreakpoint, Uri } = types;
const { DebugAdapterExecutable, DebugAdapterInlineImplementation } = types;
const { DebugAdapterNamedPipeServer, DebugAdapterServer } = types;

const MOST_PROVIDERS = 200;
const MOST_FACTORIES = 100;
const MOST_SESSIONS = 64;
const MOST_BREAKPOINTS = 2000;
const MOST_CONFIGURATIONS = 50;
/** How long a provider or factory may take, and an answer to a request of a session. */
const PATIENCE = 10_000;
const REQUEST_PATIENCE = 30_000;
/** How long a command that a variable stands for may take: it may ask the user. */
const VARIABLE_PATIENCE = 120_000;
/** Largest configuration or request (as JSON), message of an inline adapter, and text for
 * the console at once. */
const LARGEST = 1024 * 1024;
const LARGEST_MESSAGE = 8 * 1024 * 1024;
const LARGEST_TEXT = 64 * 1024;
/** How often a configuration may change its type while it is completed. */
const MOST_TYPE_CHANGES = 3;

const LATE = Symbol("late");

/** A copy of what an extension gave, if it is JSON of a bounded size. */
function plain(value, largest = LARGEST) {
  let text;
  try {
    text = JSON.stringify(value);
  } catch {
    return undefined;
  }
  if (typeof text !== "string" || text.length > largest) return undefined;
  return JSON.parse(text);
}
const isObject = (value) => !!value && typeof value === "object" && !Array.isArray(value);

/** `work`'s answer, or `LATE` after `most` milliseconds. */
function inTime(work, most) {
  let timer;
  const late = new Promise((resolve) => {
    timer = setTimeout(() => resolve(LATE), most);
    timer.unref?.();
  });
  return Promise.race([Promise.resolve().then(work), late]).finally(() => clearTimeout(timer));
}

class DebugSession {
  #debug;
  constructor(debug, { id, type, name, configuration, parent }) {
    this.#debug = debug;
    this.id = String(id);
    this.type = String(type ?? "");
    this.name = String(name ?? "");
    this.configuration = isObject(configuration) ? configuration : { type: this.type, name: this.name };
    this.workspaceFolder = debug.folder;
    this.parentSession = parent === undefined ? undefined : debug.sessions.get(String(parent));
  }
  customRequest(command, args) {
    return this.#debug.customRequest(this, command, args);
  }
  async getDebugProtocolBreakpoint() {
    return undefined;
  }
}

class Debug {
  constructor(host) {
    this.host = host;
    /** By type (`*` for all): who completes configurations, in the order they came. */
    this.providers = new Map();
    this.providerCount = 0;
    /** By type: the one that says which adapter serves it. */
    this.factories = new Map();
    /** By id, as the editor told them. */
    this.sessions = new Map();
    this.active = undefined;
    /** By `path\nline`. */
    this.breakpoints = new Map();
    /** Adapters that run here, by session. */
    this.inlines = new Map();
    this.started = new EventEmitter();
    this.ended = new EventEmitter();
    this.activeChanged = new EventEmitter();
    this.custom = new EventEmitter();
    this.breakpointsChanged = new EventEmitter();
  }

  get folder() {
    const root = this.host.root;
    if (!root) return undefined;
    this.known ??= { uri: Uri.file(root), name: path.basename(root), index: 0 };
    return this.known;
  }

  // ------------------------------------------------------------------ registering

  registerProvider(extension, type, provider, trigger = 1) {
    if (typeof type !== "string" || !type || type.length > 100) throw new Error("a debug type must be a short name");
    if (!provider || typeof provider !== "object") throw new Error("this is not a debug configuration provider");
    if (this.providerCount >= MOST_PROVIDERS) throw new Error("there are too many debug configuration providers");
    const one = { extension, provider, trigger };
    if (!this.providers.has(type)) this.providers.set(type, []);
    this.providers.get(type).push(one);
    this.providerCount++;
    return new Disposable(() => {
      const list = this.providers.get(type) ?? [];
      if (!list.includes(one)) return;
      list.splice(list.indexOf(one), 1);
      this.providerCount--;
    });
  }

  registerFactory(extension, type, factory) {
    if (typeof type !== "string" || !type || type === "*" || type.length > 100) {
      throw new Error("a debug type must be a short name");
    }
    if (typeof factory?.createDebugAdapterDescriptor !== "function") throw new Error("this is not a debug adapter factory");
    if (this.factories.has(type)) throw new Error(`a debug adapter factory for '${type}' is registered already`);
    if (this.factories.size >= MOST_FACTORIES) throw new Error("there are too many debug adapter factories");
    // Said now, so that the Extensions view tells why before anyone tries.
    this.host.denied(extension, "start its debugger");
    const one = { extension, factory };
    this.factories.set(type, one);
    return new Disposable(() => {
      if (this.factories.get(type) === one) this.factories.delete(type);
    });
  }

  // ------------------------------------------------------- what the editor asks for

  /** Completes a configuration: `before` its variables are substituted, or after. `kind`
   * is the type whose providers are asked first (the configuration may have none yet). */
  async resolve({ stage, kind, config }, token) {
    let now = plain(config);
    if (!isObject(now) || typeof kind !== "string" || !kind) throw new Error("this is not a debug configuration");
    const before = stage !== "after";
    if (before) {
      await this.host.activate("onDebug");
      await this.host.activate(`onDebugResolve:${kind}`);
    }
    const method = before ? "resolveDebugConfiguration" : "resolveDebugConfigurationWithSubstitutedVariables";
    const asked = new Set();
    const touched = new Set();
    let type = kind;
    for (let round = 0; round < MOST_TYPE_CHANGES; round++) {
      const list = [...(this.providers.get(type) ?? []), ...(this.providers.get("*") ?? [])];
      for (const one of list.filter((one) => !asked.has(one))) {
        asked.add(one);
        if (typeof one.provider[method] !== "function") continue;
        const answer = await inTime(() => one.provider[method](this.folder, now, token), PATIENCE);
        if (answer === LATE) throw new Error(`${one.extension.name} took longer than ${PATIENCE / 1000} s`);
        // As VS Code: `undefined` calls it off, `null` opens launch.json instead.
        if (answer === undefined) return { cancel: true, by: one.extension.id };
        if (answer === null) return { open: true, by: one.extension.id };
        const next = plain(answer);
        if (!isObject(next)) throw new Error(`${one.extension.name} gave something that is not a debug configuration`);
        if (JSON.stringify(next) !== JSON.stringify(now)) touched.add(one.extension.id);
        now = next;
      }
      if (!before || typeof now.type !== "string" || now.type === type) break;
      type = now.type;
      await this.host.activate(`onDebugResolve:${type}`);
    }
    return { config: now, touched: [...touched] };
  }

  /** The configurations of `kind` for a new launch.json. */
  async provide({ kind }, token) {
    if (typeof kind !== "string" || !kind) return { configurations: [] };
    await this.host.activate("onDebugInitialConfigurations");
    await this.host.activate(`onDebugResolve:${kind}`);
    const found = [];
    for (const one of this.providers.get(kind) ?? []) {
      // Those for the list of what can be started are not for a new file.
      if (one.trigger === 2 || typeof one.provider.provideDebugConfigurations !== "function") continue;
      const answer = await inTime(() => one.provider.provideDebugConfigurations(this.folder, token), PATIENCE);
      if (answer === LATE) continue;
      for (const config of [answer ?? []].flat().slice(0, MOST_CONFIGURATIONS)) {
        const copy = plain(config);
        if (isObject(copy)) found.push(copy);
      }
    }
    return { configurations: found.slice(0, MOST_CONFIGURATIONS), touched: found.length > 0 };
  }

  /** What `${command:name}` stands for in a configuration of `kind`: the command a debugger
   * of that type names for it, or the command of that name. */
  async variable({ kind, name, config }) {
    if (typeof name !== "string" || !name || name.length > 300) return null;
    let command = name;
    for (const { manifest } of this.host.extensions.values()) {
      for (const debuggerOf of [manifest.contributes?.debuggers ?? []].flat()) {
        const named = debuggerOf?.type === kind && debuggerOf.variables?.[name];
        if (typeof named === "string") command = named;
      }
    }
    await this.host.activate(`onCommand:${command}`);
    const own = this.host.commands.get(command);
    if (!own) return null;
    const answer = await inTime(() => own.call(plain(config) ?? {}), VARIABLE_PATIENCE);
    if (answer === LATE) throw new Error(`the command for \${command:${name}} took too long`);
    if (answer === undefined || answer === null) return { cancel: true, by: own.extension.id };
    if (typeof answer !== "string" && typeof answer !== "number") {
      throw new Error(`the command for \${command:${name}} gave no text`);
    }
    return { value: String(answer).slice(0, LARGEST), by: own.extension.id };
  }

  /** Which adapter serves a session of `kind`: `contributed` for the program the manifest
   * names, or what the extension's factory makes. */
  async adapter({ session: id, kind, configuration, executable }) {
    const found = this.factories.get(kind);
    if (!found) return { use: "contributed" };
    const { extension, factory } = found;
    if (!this.host.full) throw new Error("this extension may not start debuggers");
    const session = new DebugSession(this, { id, type: kind, name: configuration?.name, configuration });
    const given = isObject(executable)
      ? new DebugAdapterExecutable(String(executable.command), [executable.args ?? []].flat().map(String), {})
      : undefined;
    const made = await inTime(() => factory.createDebugAdapterDescriptor(session, given), PATIENCE);
    if (made === LATE) throw new Error(`${extension.name} took longer than ${PATIENCE / 1000} s`);
    if (made === undefined || made === null) {
      if (given) return { use: "contributed" };
      throw new Error(`${extension.name} gave no debug adapter`);
    }
    if (made instanceof DebugAdapterInlineImplementation) {
      this.inline(String(id), extension, made.implementation);
      return { use: "inline" };
    }
    if (made instanceof DebugAdapterServer) {
      return { use: "server", port: made.port, host: typeof made.host === "string" ? made.host : null };
    }
    if (made instanceof DebugAdapterNamedPipeServer) {
      this.host.missing(extension, "debug adapters on named pipes");
      throw new Error("Knurl can't reach debug adapters on named pipes");
    }
    if (made instanceof DebugAdapterExecutable || typeof made.command === "string") {
      const options = isObject(made.options) ? made.options : {};
      const env = Object.entries(isObject(options.env) ? options.env : {})
        .filter(([, value]) => typeof value === "string")
        .slice(0, 500);
      return {
        use: "executable",
        command: String(made.command),
        args: [made.args ?? []].flat().slice(0, 1000).map(String),
        cwd: typeof options.cwd === "string" ? options.cwd : null,
        env: Object.fromEntries(env),
      };
    }
    throw new Error(`${extension.name} gave a debug adapter Knurl does not know`);
  }

  inline(id, extension, adapter) {
    if (typeof adapter?.handleMessage !== "function" || typeof adapter?.onDidSendMessage !== "function") {
      throw new Error(`${extension.name} gave an inline debug adapter that is not one`);
    }
    if (this.inlines.size >= MOST_SESSIONS) throw new Error("too many debug adapters run here");
    this.endInline(id);
    const listening = adapter.onDidSendMessage((message) => {
      const copy = plain(message, LARGEST_MESSAGE);
      if (!isObject(copy)) return this.host.failed(extension, new Error("its debug adapter sent a message too large or not JSON"));
      this.host.notify("knurl/debugMessage", { session: id, message: copy });
    });
    this.inlines.set(id, { extension, adapter, listening });
  }

  endInline(id) {
    const one = this.inlines.get(id);
    if (!one) return;
    this.inlines.delete(id);
    try {
      one.listening?.dispose?.();
      one.adapter.dispose?.();
    } catch (error) {
      this.host.failed(one.extension, error);
    }
  }

  // --------------------------------------------------------- what the editor says

  send({ session, message }) {
    const one = this.inlines.get(String(session));
    if (!one || !isObject(message)) return;
    try {
      one.adapter.handleMessage(message);
    } catch (error) {
      this.host.failed(one.extension, error);
    }
  }

  didStart(told) {
    if (!isObject(told) || this.sessions.size >= MOST_SESSIONS) return;
    const session = new DebugSession(this, told);
    this.sessions.set(session.id, session);
    this.started.fire(session);
  }

  didEnd({ id }) {
    const key = String(id);
    this.endInline(key);
    const session = this.sessions.get(key);
    if (!session) return;
    this.sessions.delete(key);
    if (this.active === session) {
      this.active = undefined;
      this.activeChanged.fire(undefined);
    }
    this.ended.fire(session);
  }

  didFocus({ id }) {
    const session = id === null || id === undefined ? undefined : this.sessions.get(String(id));
    if (session === this.active) return;
    this.active = session;
    this.activeChanged.fire(session);
  }

  didHear({ id, event, body }) {
    const session = this.sessions.get(String(id));
    if (session) this.custom.fire({ session, event: String(event), body });
  }

  /** The editor's breakpoints, all of them: what changed is told. */
  didChangeBreakpoints({ breakpoints }) {
    const seen = new Set();
    const [added, changed] = [[], []];
    for (const one of [breakpoints ?? []].flat().slice(0, MOST_BREAKPOINTS)) {
      if (typeof one?.path !== "string" || !Number.isInteger(one.line) || one.line < 0) continue;
      const key = `${one.path}\n${one.line}`;
      seen.add(key);
      const about = {
        enabled: one.enabled !== false,
        condition: one.condition ?? undefined,
        hitCondition: one.hitCondition ?? undefined,
        logMessage: one.logMessage ?? undefined,
      };
      const known = this.breakpoints.get(key);
      if (!known) {
        const where = new Location(Uri.file(one.path), new Position(one.line, 0));
        const made = new SourceBreakpoint(where, about.enabled, about.condition, about.hitCondition, about.logMessage);
        this.breakpoints.set(key, made);
        added.push(made);
      } else if (Object.keys(about).some((name) => known[name] !== about[name])) {
        Object.assign(known, about);
        changed.push(known);
      }
    }
    const removed = [];
    for (const [key, known] of this.breakpoints) {
      if (seen.has(key)) continue;
      this.breakpoints.delete(key);
      removed.push(known);
    }
    if (added.length || removed.length || changed.length) this.breakpointsChanged.fire({ added, removed, changed });
  }

  handlers() {
    return {
      "knurl/debugResolve": (params, token) => this.resolve(params ?? {}, token),
      "knurl/debugProvide": (params, token) => this.provide(params ?? {}, token),
      "knurl/debugVariable": (params) => this.variable(params ?? {}),
      "knurl/debugAdapter": (params) => this.adapter(params ?? {}),
      "knurl/debugSend": (params) => this.send(params ?? {}),
      "knurl/debugStarted": (params) => this.didStart(params),
      "knurl/debugEnded": (params) => this.didEnd(params ?? {}),
      "knurl/debugActive": (params) => this.didFocus(params ?? {}),
      "knurl/debugEvent": (params) => this.didHear(params ?? {}),
      "knurl/debugBreakpoints": (params) => this.didChangeBreakpoints(params ?? {}),
    };
  }

  // ------------------------------------------------------- what extensions ask for

  async customRequest(session, command, args) {
    if (!this.host.full) {
      this.host.denied(this.host.caller(), "talk to debug sessions");
      throw new Error("this extension may not talk to debug sessions");
    }
    if (typeof command !== "string" || !command || command.length > 200) throw new Error("this is not a request");
    const copy = args === undefined ? null : plain(args);
    if (copy === undefined) throw new Error("the request's arguments are too large or not JSON");
    const asked = this.host.request("knurl/debugRequest", { session: session.id, command, arguments: copy });
    const answer = await inTime(() => asked, REQUEST_PATIENCE);
    if (answer === LATE) throw new Error(`the debugger did not answer '${command}' in ${REQUEST_PATIENCE / 1000} s`);
    return answer ?? undefined;
  }

  async start(extension, what, more) {
    const parent = more instanceof DebugSession ? more : more?.parentSession;
    const options = more instanceof DebugSession || !isObject(more) ? {} : more;
    const params = { extension: extension.id, noDebug: options.noDebug === true, parent: parent?.id ?? null };
    if (typeof what === "string") {
      if (!what || what.length > 200) return false;
      params.name = what;
    } else {
      const config = plain(what);
      if (!isObject(config)) throw new Error("this is not a debug configuration");
      params.configuration = config;
    }
    return (await this.host.request("knurl/startDebugging", params)) === true;
  }

  async stop(session) {
    await this.host.request("knurl/stopDebugging", { session: session?.id ?? null });
  }

  async changeBreakpoints(extension, list, add) {
    const told = [];
    for (const one of [list ?? []].flat().slice(0, MOST_BREAKPOINTS)) {
      const uri = one?.location?.uri;
      if (!(one instanceof SourceBreakpoint) || uri?.scheme !== "file") {
        this.host.missing(extension, "breakpoints on functions");
        continue;
      }
      told.push({
        path: uri.fsPath,
        line: one.location.range?.start?.line ?? 0,
        enabled: one.enabled !== false,
        condition: typeof one.condition === "string" ? one.condition : null,
        hitCondition: typeof one.hitCondition === "string" ? one.hitCondition : null,
        logMessage: typeof one.logMessage === "string" ? one.logMessage : null,
      });
    }
    if (!told.length) return;
    await this.host.request("knurl/changeBreakpoints", { extension: extension.id, add, breakpoints: told });
  }

  say(text) {
    const words = String(text ?? "").slice(0, LARGEST_TEXT);
    if (words) this.host.notify("knurl/debugConsole", { text: words });
  }

  /** `vscode.debug` for one extension. */
  api(extension) {
    const debug = this;
    return {
      get activeDebugSession() {
        return debug.active;
      },
      get breakpoints() {
        return [...debug.breakpoints.values()];
      },
      activeDebugConsole: {
        append: (text) => debug.say(text),
        appendLine: (text) => debug.say(`${text ?? ""}\n`),
      },
      onDidStartDebugSession: this.started.event,
      onDidTerminateDebugSession: this.ended.event,
      onDidChangeActiveDebugSession: this.activeChanged.event,
      onDidReceiveDebugSessionCustomEvent: this.custom.event,
      onDidChangeBreakpoints: this.breakpointsChanged.event,
      registerDebugConfigurationProvider: (type, provider, trigger) =>
        this.registerProvider(extension, type, provider, trigger),
      registerDebugAdapterDescriptorFactory: (type, factory) => this.registerFactory(extension, type, factory),
      startDebugging: (folder, what, more) => this.start(extension, what, more),
      stopDebugging: (session) => this.stop(session),
      addBreakpoints: (list) => this.changeBreakpoints(extension, list, true),
      removeBreakpoints: (list) => this.changeBreakpoints(extension, list, false),
      asDebugSourceUri: (source) =>
        typeof source?.path === "string" && path.isAbsolute(source.path)
          ? Uri.file(source.path)
          : Uri.parse(`debug:${encodeURIComponent(String(source?.name ?? "source"))}`),
    };
  }
}

module.exports = { Debug, DebugSession };
