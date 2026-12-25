// Terminals an extension opens. One that runs a program only with full access: what is
// typed there runs. A pseudoterminal (`pty`) runs nothing: the editor shows what the
// extension writes and gives it what is typed there, so any extension may have one. Its
// output goes one piece at a time, each when the editor took the last (ADR-046).
"use strict";

const { EventEmitter, Uri } = require("./types.cjs");

/** Most characters sent to the editor at once: at most 3 bytes of UTF-8 each, under the
 * 64 KiB it takes. */
const PIECE = 16 * 1024;
/** Most characters of one pseudoterminal that wait to be sent: what is written beyond is
 * left out, and the terminal says so. */
const MOST_WAITING = 2 * 1024 * 1024;
/** `TerminalExitReason`. */
const REASON = { unknown: 0, process: 2, user: 3, extension: 4 };

/** An exit code as the editor takes it: a 32-bit integer, or none. */
const exitCode = (code) => (Number.isInteger(code) && code >= -(2 ** 31) && code < 2 ** 31 ? code : null);
/** A size as the editor takes it: a positive integer, or none. */
const cells = (n) => (Number.isInteger(n) && n > 0 ? n : undefined);

class Terminals {
  constructor(host) {
    this.host = host;
    this.opened = new EventEmitter();
    this.closed = new EventEmitter();
    /** By the number the editor gave them: the ones `window.terminals` lists. */
    this.open = new Map();
    /** Pseudoterminals by the same number, also those of tasks. */
    this.ptys = new Map();
  }

  /** `(name, program, arguments)` or an object with these and more. */
  create(extension, given) {
    const { host } = this;
    const [name, shellPath, shellArgs] = given;
    const options = name && typeof name === "object" ? name : { name, shellPath, shellArgs };
    if (options.pty) {
      const { pty } = options;
      if (typeof pty.onDidWrite !== "function" || typeof pty.open !== "function") {
        throw new Error("a pseudoterminal needs onDidWrite and open");
      }
    } else if (!host.full) {
      host.denied(extension, "open terminals that run programs");
      throw new Error("this extension may not open terminals that run programs");
    }
    const terminal = this.make(options, extension);
    this.opened.fire(terminal);
    return terminal;
  }

  make(options, extension) {
    const { host } = this;
    const { pty } = options;
    const name = String(options.name ?? extension.name);
    let asked;
    if (pty) {
      asked = { extension: extension.id, name, pty: true };
    } else {
      const env = Object.entries(options.env ?? {}).filter(([, value]) => typeof value === "string");
      asked = {
        name,
        program: options.shellPath,
        arguments: [options.shellArgs ?? []].flat().map(String),
        folder: options.cwd instanceof Uri ? options.cwd.fsPath : options.cwd,
        env: Object.fromEntries(env),
      };
    }
    // Asked for once the code that made it has run on: a `show()` right after
    // `createTerminal`, as most write it, goes with it, while the user still waits on
    // the command that made it (later, an extension with limits may not show it).
    let sent = false;
    const started = new Promise((resolve) => queueMicrotask(resolve)).then(() => {
      sent = true;
      return host.request("knurl/terminal", asked);
    });
    // What was asked of it before it was there comes after, in order.
    let last = started.then(({ id, cols, rows }) => {
      this.open.set(id, terminal);
      if (pty) this.bind(extension, id, pty, { columns: cols, rows });
      return id;
    });
    const then = (work) => {
      last = last.then(async (id) => {
        if (!terminal.exitStatus) await work(id);
        return id;
      });
      last.catch((error) => host.failed(extension, error));
    };
    then(async () => {});
    const terminal = {
      name,
      creationOptions: Object.freeze({ ...options }),
      // A pseudoterminal has no process.
      processId: pty
        ? Promise.resolve(undefined)
        : started.then(
            ({ pid }) => pid ?? undefined,
            () => undefined,
          ),
      exitStatus: undefined,
      state: { isInteractedWith: false, shell: undefined },
      shellIntegration: undefined,
      sendText: (text, enter = true) => {
        const typed = String(text).replace(/\r?\n/g, "\r");
        const all = enter ? `${typed}\r` : typed;
        // What is "typed" into a pseudoterminal is its own extension's to read.
        if (pty) then((id) => this.typed({ id, data: all }));
        else then((id) => host.request("knurl/terminalText", { id, text: all }));
      },
      show: (keepFocus) => {
        // Shown more than once before it is there: focused if any of them asked.
        if (!sent) asked.show = { focus: !keepFocus || Boolean(asked.show?.focus) };
        else then((id) => host.request("knurl/terminalShow", { id, focus: !keepFocus }));
      },
      hide: () => {},
      dispose: () =>
        then((id) => {
          const state = this.ptys.get(id);
          if (state) state.disposed = true;
          return host.request("knurl/terminalClose", { id });
        }),
    };
    return terminal;
  }

  /** Lets `pty` write what terminal `id` shows, and opens it with `size`. */
  bind(extension, id, pty, size) {
    const { host } = this;
    const state = {
      id,
      pty,
      extension,
      queue: [],
      waiting: 0,
      dropped: 0,
      sending: false,
      /** The exit code it closed with (`null`: none), once it closed by itself. */
      closing: undefined,
      ended: false,
      disposed: false,
      subscriptions: [],
    };
    this.ptys.set(id, state);
    const listen = (event, handler) => {
      if (typeof event !== "function") return;
      state.subscriptions.push(
        event((value) => {
          try {
            handler(value);
          } catch (error) {
            host.failed(extension, error);
          }
        }),
      );
    };
    const tell = (method, params) => {
      if (!state.ended && state.closing === undefined) host.request(method, params).catch(() => {});
    };
    listen(pty.onDidWrite, (data) => this.write(state, data));
    listen(pty.onDidClose, (code) => this.end(state, code));
    listen(pty.onDidChangeName, (name) => tell("knurl/terminalName", { id, name: String(name ?? "") }));
    listen(pty.onDidOverrideDimensions, (dimensions) =>
      tell("knurl/terminalSize", { id, cols: cells(dimensions?.columns), rows: cells(dimensions?.rows) }),
    );
    this.call(state, "open", cells(size?.columns) && cells(size?.rows) ? size : undefined);
  }

  /** Calls a function of a pseudoterminal; what goes wrong is its extension's to see. */
  call(state, name, ...given) {
    try {
      const done = state.pty[name]?.(...given);
      if (typeof done?.catch === "function") done.catch((error) => this.host.failed(state.extension, error));
    } catch (error) {
      this.host.failed(state.extension, error);
    }
  }

  write(state, data) {
    if (state.ended || state.closing !== undefined) return;
    const text = typeof data === "string" ? data : String(data ?? "");
    if (!text) return;
    if (state.waiting + text.length > MOST_WAITING) {
      state.dropped += text.length;
      return;
    }
    state.queue.push(text);
    state.waiting += text.length;
    this.send(state);
  }

  /** The next piece of what waits: never half of a character. */
  static piece(state) {
    let piece = "";
    while (state.queue.length && piece.length < PIECE) {
      const room = PIECE - piece.length;
      const first = state.queue[0];
      if (first.length <= room) {
        piece += state.queue.shift();
        continue;
      }
      let cut = room;
      const unit = first.charCodeAt(cut - 1);
      if (unit >= 0xd800 && unit <= 0xdbff) cut--;
      if (cut === 0) break;
      piece += first.slice(0, cut);
      state.queue[0] = first.slice(cut);
    }
    state.waiting -= piece.length;
    return piece;
  }

  /** Sends what waits, one piece at a time, each once the editor took the last. */
  async send(state) {
    if (state.sending) return;
    state.sending = true;
    try {
      while (state.queue.length && !state.ended) {
        const data = Terminals.piece(state);
        await this.host.request("knurl/terminalWrite", { id: state.id, data });
        if (state.dropped && !state.queue.length) {
          const left = state.dropped;
          state.dropped = 0;
          const said = `\r\n\x1b[0m[${left} characters were left out: the extension wrote faster than they can be shown]\r\n`;
          state.queue.push(said);
          state.waiting += said.length;
        }
      }
    } catch {
      // Not taken: the terminal is gone, or the editor would not have more.
      state.queue = [];
      state.waiting = 0;
    } finally {
      state.sending = false;
      if (state.closing !== undefined && !state.ended) this.finish(state);
    }
  }

  /** The pseudoterminal closed by itself: its terminal ends once what it wrote is shown. */
  end(state, code) {
    if (state.ended || state.closing !== undefined) return;
    state.closing = exitCode(code);
    if (!state.sending) this.finish(state);
  }

  finish(state) {
    state.ended = true;
    this.host.request("knurl/terminalEnd", { id: state.id, code: state.closing }).catch(() => {});
  }

  /** The editor gives what was typed into a pseudoterminal. */
  typed({ id, data }) {
    const state = this.ptys.get(id);
    if (state && !state.ended && state.closing === undefined) this.call(state, "handleInput", String(data ?? ""));
  }

  /** The editor gives a pseudoterminal's new size. */
  resized({ id, cols, rows }) {
    const state = this.ptys.get(id);
    if (state && !state.ended && cells(cols) && cells(rows)) this.call(state, "setDimensions", { columns: cols, rows });
  }

  /** The editor says that one is gone. */
  gone({ id, code }) {
    let reason = code === null || code === undefined ? REASON.unknown : REASON.process;
    const state = this.ptys.get(id);
    if (state) {
      this.ptys.delete(id);
      const byItself = state.closing !== undefined;
      state.ended = true;
      state.queue = [];
      for (const one of state.subscriptions) one?.dispose?.();
      // Closed by the user or by `dispose`: it is told to stop.
      if (!byItself) this.call(state, "close");
      reason = byItself || state.disposed ? REASON.extension : REASON.user;
      code = byItself ? state.closing : null;
    }
    const terminal = this.open.get(id);
    if (!terminal) return;
    this.open.delete(id);
    terminal.exitStatus = { code: code ?? undefined, reason };
    this.closed.fire(terminal);
  }

  /** The functions of `window` for them. */
  api(extension) {
    const all = this.open;
    return {
      createTerminal: (...given) => this.create(extension, given),
      get terminals() {
        return [...all.values()];
      },
      activeTerminal: undefined,
      onDidOpenTerminal: this.opened.event,
      onDidCloseTerminal: this.closed.event,
    };
  }
}

module.exports = { Terminals };
