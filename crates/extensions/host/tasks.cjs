// Tasks of extensions. A program never starts one itself: it says what the task runs, and
// the editor runs it the way it runs those of tasks.json, in its own terminal, after asking
// the user if the user did not start it. See ADR-032. A task the extension runs itself
// (`CustomExecution`) starts no program: when the editor runs it, its callback makes the
// pseudoterminal the editor shows as the task's terminal, and it ends when that closes
// (ADR-046).
"use strict";

const { CancellationTokenSource, Disposable, EventEmitter, Task, TaskScope } = require("./types.cjs");

/** Most tasks of one provider, of all at once, providers and executions that run. */
const MOST_OF_ONE = 500;
const MOST = 2000;
const MOST_PROVIDERS = 200;
const MOST_RUNNING = 200;
/** How long one provider may take to answer. */
const PATIENCE = 10_000;
/** Longest name and type, and longest word of a command, folder or value (the editor
 * checks again: a command that does not fit is refused there, not cut short). */
const NAME = 200;
const WORD = 32 * 1024;
const MOST_WORDS = 1000;
const MOST_ENV = 500;
/** Names of problem matchers told. */
const MOST_MATCHERS = 20;

/** What VS Code's extensions wait for to make their tasks. */
const RUN_TASK = "onCommand:workbench.action.tasks.runTask";

const text = (value, most) => String(value ?? "").slice(0, most);
/** A word of a command: plain, or quoted so that nothing in it means anything to a shell. */
const word = (given) => {
  if (typeof given === "string") return { text: given, quoted: false };
  if (given && typeof given.value === "string") return { text: given.value, quoted: !!given.quoting };
  // Text written as a list is one word.
  if (given && Array.isArray(given.value)) return { text: given.value.join(" "), quoted: !!given.quoting };
  return undefined;
};
const fits = (one) => one !== undefined && one.text.length <= WORD;

/** Whether two values of a task's definition are the same. */
function same(a, b) {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || !a || !b) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => same(a[key], b[key]));
}

/** Whether a task made by a provider is the one an entry of tasks.json names: each key of
 * its definition has the entry's value. */
function names(definition, entry) {
  if (!definition || definition.type !== entry.type) return false;
  return Object.keys(definition).every((key) => definition[key] === undefined || same(definition[key], entry[key]));
}

/** Gives up on `work` after a while; what goes wrong is the extension's to see. */
function patiently(host, extension, work) {
  let timer;
  const late = new Promise((resolve) => {
    timer = setTimeout(() => {
      host.failed(extension, new Error(`its tasks took longer than ${PATIENCE / 1000} s`));
      resolve(undefined);
    }, PATIENCE);
    timer.unref?.();
  });
  const done = Promise.resolve()
    .then(work)
    .catch((error) => {
      if (error?.name !== "Canceled") host.failed(extension, error);
      return undefined;
    });
  return Promise.race([done, late]).finally(() => clearTimeout(timer));
}

class Tasks {
  constructor(host) {
    this.host = host;
    /** By type: who makes tasks of it. */
    this.providers = new Map();
    this.count = 0;
    /** What the editor was told last, by key: so that it can say which one runs. */
    this.made = new Map();
    this.nextKey = 1;
    /** What runs, by the id of its execution. */
    this.running = new Map();
    this.nextRun = 1;
    this.started = new EventEmitter();
    this.ended = new EventEmitter();
    this.processStarted = new EventEmitter();
    this.processEnded = new EventEmitter();
  }

  register(extension, type, provider) {
    if (typeof type !== "string" || !type || type.length > 100) throw new Error("a task type must be a short name");
    if (this.count >= MOST_PROVIDERS) throw new Error("there are too many task providers");
    const one = { extension, provider };
    if (!this.providers.has(type)) this.providers.set(type, []);
    this.providers.get(type).push(one);
    this.count++;
    return new Disposable(() => {
      const list = this.providers.get(type) ?? [];
      if (!list.includes(one)) return;
      list.splice(list.indexOf(one), 1);
      this.count--;
    });
  }

  /** Every type that extensions say they make tasks of. */
  declared() {
    const types = new Set();
    for (const { manifest } of this.host.extensions.values()) {
      for (const definition of [manifest.contributes?.taskDefinitions ?? []].flat()) {
        if (typeof definition?.type === "string") types.add(definition.type);
      }
    }
    return types;
  }

  /** Starts the extensions that make tasks of `types`. */
  async wake(types) {
    await this.host.activate(RUN_TASK);
    for (const type of types) await this.host.activate(`onTaskType:${type}`);
  }

  /** The tasks providers make, as [task, extension], of `type` only if one is given. */
  async provide(type, token) {
    const asked = [];
    for (const [kind, list] of this.providers) {
      if (type !== undefined && kind !== type) continue;
      for (const { extension, provider } of list) {
        asked.push(
          patiently(this.host, extension, () => provider.provideTasks?.(token)).then((tasks) =>
            [tasks ?? []].flat().slice(0, MOST_OF_ONE).map((task) => [task, extension]),
          ),
        );
      }
    }
    return (await Promise.all(asked)).flat().slice(0, MOST);
  }

  /** The task a provider makes for an entry of tasks.json, by its `resolveTask` or else
   * among the ones it makes by itself. */
  async resolve(entry, made, token) {
    if (typeof entry?.type !== "string") return undefined;
    const list = this.providers.get(entry.type) ?? [];
    for (const { extension, provider } of list) {
      if (typeof provider.resolveTask !== "function") continue;
      const label = typeof entry.label === "string" ? entry.label : entry.type;
      const asked = new Task(entry, TaskScope.Workspace, label, entry.type);
      const task = await patiently(this.host, extension, () => provider.resolveTask(asked, token));
      if (task?.execution) return [task, extension];
    }
    made ??= await this.provide(entry.type, token);
    return made.find(([task]) => names(task.definition, entry));
  }

  /** A task as the editor reads it, or why it can't run here. */
  told(task, extension, key) {
    const execution = task?.execution;
    if (!execution) return { why: "the task has nothing to run" };
    const about = typeof execution.callback === "function" ? { kind: "custom" } : Tasks.command(execution);
    if (about.why) return about;
    const group = task.group?.id ?? task.group?.kind ?? task.group;
    const reveal = { 2: "silent", 3: "never" }[task.presentationOptions?.reveal] ?? "always";
    const matchers = [task.problemMatchers ?? []].flat().filter((name) => typeof name === "string");
    return {
      task: {
        key,
        name: text(task.name, NAME),
        source: text(task.source ?? extension.name, NAME),
        type: text(task.definition?.type, NAME),
        detail: text(task.detail, 300),
        ...about,
        group: group === "build" || group === "test" ? group : undefined,
        isDefault: !!(task.group?.isDefault ?? task.group?.default),
        background: !!task.isBackground,
        reveal,
        matchers: matchers.slice(0, MOST_MATCHERS),
      },
    };
  }

  /** What a shell or process execution runs, as the editor reads it, or why it can't. */
  static command(execution) {
    const options = execution.options ?? {};
    let about;
    if (typeof execution.process === "string") {
      about = { kind: "process", command: { text: execution.process, quoted: true }, args: execution.args ?? [] };
    } else if (typeof execution.commandLine === "string") {
      about = { kind: "shell", line: true, command: { text: execution.commandLine, quoted: false }, args: [] };
    } else if (execution.command !== undefined) {
      about = { kind: "shell", command: word(execution.command), args: execution.args ?? [] };
    } else return { why: "the task has nothing to run" };
    if (!Array.isArray(about.args) || about.args.length > MOST_WORDS) return { why: "it has too many arguments" };
    about.args = about.args.map(word);
    if (![about.command, ...about.args].every(fits)) return { why: "its command is too long or not text" };
    const env = Object.entries(options.env ?? {}).filter(([, value]) => typeof value === "string");
    if (env.length > MOST_ENV) return { why: "it sets too many environment variables" };
    const shell = typeof options.executable === "string" && {
      executable: options.executable,
      args: Array.isArray(options.shellArgs) ? options.shellArgs.map(String) : undefined,
    };
    return {
      ...about,
      cwd: typeof options.cwd === "string" ? options.cwd : (options.cwd?.fsPath ?? undefined),
      env: Object.fromEntries(env),
      shell: shell || undefined,
    };
  }

  /** Keeps a task the editor is told of, so that it can say which runs. */
  keep(task, extension) {
    const key = String(this.nextKey++);
    const told = this.told(task, extension, key);
    if (!told.task) return undefined;
    this.made.set(key, { task, extension });
    return told.task;
  }

  /** What the editor asks for "Run Task": all tasks providers make, and those that the
   * entries of tasks.json in `wanted` name. */
  async ask({ wanted = [] }, token) {
    const entries = wanted.filter((one) => one && typeof one.type === "string").slice(0, MOST);
    await this.wake(new Set([...this.declared(), ...entries.map((one) => one.type)]));
    const made = await this.provide(undefined, token);
    this.made.clear();
    const taken = new Set();
    const resolved = [];
    for (const entry of wanted) {
      const found = entries.includes(entry) && (await this.resolve(entry, made, token));
      if (found) taken.add(found[0]);
      resolved.push(found ? (this.keep(...found) ?? null) : null);
    }
    // One that an entry names is shown as the entry.
    const provided = made.filter(([task]) => !taken.has(task)).map((one) => this.keep(...one));
    return { provided: provided.filter(Boolean), resolved };
  }

  /** What an extension gets back: the editor runs the task, and says when it ends. */
  execution(id, task, extension) {
    const run = {
      task,
      terminate: () => {
        this.host.request("knurl/terminateTask", { execution: id }).catch(() => {});
      },
    };
    this.running.set(id, { run, extension, process: false, custom: false });
    return run;
  }

  async execute(extension, given) {
    let task = given;
    if (!(task instanceof Object)) throw new Error("this is not a task");
    if (!task.execution) {
      // As VS Code does: the provider of its type completes it.
      const source = new CancellationTokenSource();
      const found = await this.resolve({ ...task.definition, label: task.name }, undefined, source.token);
      if (found) task = found[0];
    }
    const told = this.told(task, extension);
    if (!told.task) throw new Error(`Knurl can't run this task: ${told.why}`);
    if (this.running.size >= MOST_RUNNING) throw new Error("too many tasks run already");
    const id = `x${this.nextRun++}`;
    // Known before the editor can say that it started.
    const run = this.execution(id, task, extension);
    let answer;
    try {
      answer = await this.host.request("knurl/executeTask", { extension: extension.id, execution: id, task: told.task });
    } catch (error) {
      this.running.delete(id);
      throw error;
    }
    if (answer !== true) {
      this.running.delete(id);
      throw new Error("the task was not run");
    }
    return run;
  }

  /** `fetchTasks`: the ones providers in this program make. */
  async fetch(filter) {
    const type = typeof filter?.type === "string" ? filter.type : undefined;
    await this.wake(type === undefined ? this.declared() : [type]);
    const source = new CancellationTokenSource();
    return (await this.provide(type, source.token)).map(([task]) => task);
  }

  /** The editor says that a task started: one an extension ran, or one it made that the
   * user chose. */
  didStart({ execution: id, key, pid }) {
    let known = this.running.get(id);
    if (!known) {
      const made = this.made.get(key);
      if (!made || this.running.size >= MOST_RUNNING) return;
      this.execution(id, made.task, made.extension);
      known = this.running.get(id);
    }
    this.started.fire({ execution: known.run });
    if (typeof pid === "number") {
      known.process = true;
      this.processStarted.fire({ execution: known.run, processId: pid });
    }
  }

  didEnd({ execution: id, code }) {
    const known = this.running.get(id);
    if (!known) return;
    this.running.delete(id);
    // One it ran itself ends with the code its pseudoterminal closed with.
    if (known.process || known.custom) {
      this.processEnded.fire({ execution: known.run, exitCode: code ?? undefined });
    }
    this.ended.fire({ execution: known.run });
  }

  /** The editor runs a task the extension runs itself: its callback makes the
   * pseudoterminal that writes to the editor's terminal `terminal`. The editor may say
   * that it started before or after this. */
  async runCustom({ execution: id, key, terminal, cols, rows }) {
    let known = this.running.get(id);
    if (!known) {
      const made = this.made.get(key);
      if (!made) throw new Error("this task is not known any more");
      if (this.running.size >= MOST_RUNNING) throw new Error("too many tasks run already");
      this.execution(id, made.task, made.extension);
      known = this.running.get(id);
    }
    const { task } = known.run;
    const { extension } = known;
    const callback = task.execution?.callback;
    if (typeof callback !== "function") throw new Error("this task is not one its extension runs itself");
    known.custom = true;
    const pty = await patiently(this.host, extension, () => callback(task.definition));
    if (typeof pty?.onDidWrite !== "function" || typeof pty?.open !== "function") {
      throw new Error("it gave no pseudoterminal for the task");
    }
    // Stopped meanwhile: the editor's terminal is gone already.
    if (!this.running.has(id)) {
      try {
        pty.close?.();
      } catch (error) {
        this.host.failed(extension, error);
      }
      return false;
    }
    this.host.terminals.bind(extension, terminal, pty, { columns: cols, rows });
    return true;
  }

  handlers() {
    return {
      "knurl/tasks": (params, token) => this.ask(params ?? {}, token),
      "knurl/taskStarted": (params) => this.didStart(params ?? {}),
      "knurl/taskEnded": (params) => this.didEnd(params ?? {}),
      "knurl/runCustomTask": (params) => this.runCustom(params ?? {}),
    };
  }

  /** `vscode.tasks` for one extension. */
  api(extension) {
    const running = this.running;
    return {
      registerTaskProvider: (type, provider) => this.register(extension, type, provider),
      fetchTasks: (filter) => this.fetch(filter),
      executeTask: (task) => this.execute(extension, task),
      get taskExecutions() {
        return [...running.values()].map(({ run }) => run);
      },
      onDidStartTask: this.started.event,
      onDidEndTask: this.ended.event,
      onDidStartTaskProcess: this.processStarted.event,
      onDidEndTaskProcess: this.processEnded.event,
    };
  }
}

module.exports = { Tasks, names };
