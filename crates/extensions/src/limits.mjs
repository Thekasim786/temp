// Runs inside an extension's language server before the server itself, in Node.js with its
// permission model on. It adds nothing to what the server may do. It makes the limits
// ones a program can live with, and closes what older Node.js versions leave open:
//
// - A file it may not read looks like a file that does not exist. Node.js throws an error
//   of its own instead, also where only a callback is expected, which ends servers that
//   just look for a settings file in the folders above the project.
// - The folders above the ones it may read look like plain folders, so finding out whether
//   the project's path contains links works.
// - Without permission for the network, connections fail. Newer versions of Node.js check
//   that themselves; before that, this is what there is. It stops ordinary code, not code
//   written to get around it.
// - What servers start other programs for is answered here, so they need no permission for
//   that: where a module is, and the questions Python's server asks Python, with what the
//   editor found out.
import fs from "node:fs";
import net from "node:net";
import dgram from "node:dgram";
import dns from "node:dns";
import path from "node:path";
import childProcess from "node:child_process";
import { EventEmitter } from "node:events";
import { createRequire, syncBuiltinESMExports } from "node:module";

const { roots, network, python } = JSON.parse("@SETTINGS@");
const windows = process.platform === "win32";
const denied = (error) => error?.code === "ERR_ACCESS_DENIED";

/** One spelling for a path given as text, bytes or a file: address; "" for others. */
const plain = (given) => {
  try {
    let text = given instanceof URL ? decodeURIComponent(given.pathname) : String(given);
    if (windows && given instanceof URL) text = text.replace(/^\//, "");
    text = path.resolve(text.replace(/^\\\\\?\\/, ""));
    return windows ? text.toLowerCase() : text;
  } catch {
    return "";
  }
};
const above = roots.map((root) => plain(root)).flatMap((root) => {
  const folders = [];
  for (let at = path.dirname(root); ; at = path.dirname(at)) {
    folders.push(at);
    if (at === path.dirname(at)) return folders;
  }
});
const isAbove = new Set(above);

// As Node.js numbers them: its own on Windows, the system's elsewhere.
const NUMBERS = { ENOENT: [-4058, -2], EINVAL: [-4071, -22], ENETUNREACH: [-4062, -101] };
const numberOf = (code) => NUMBERS[code][windows ? 0 : 1];
const failure = (code, what, name, file) =>
  Object.assign(new Error(`${code}: ${what}, ${name} '${file}'`), {
    code,
    errno: numberOf(code),
    syscall: name,
    path: String(file),
  });

/** What `name` finds at a place the server may not read: a value, or an error thrown. */
const answer = (name, args) => {
  const [file, options] = args;
  if (name === "exists") return isAbove.has(plain(file));
  if (isAbove.has(plain(file))) {
    if (name === "stat" || name === "lstat") return original.statSync(roots[0], pick(options));
    if (name === "access") return undefined;
    if (name.startsWith("realpath")) return path.resolve(String(file));
    if (name === "readlink") throw failure("EINVAL", "invalid argument", name, file);
  }
  if (options?.throwIfNoEntry === false) return undefined;
  throw failure("ENOENT", "no such file or directory", name, file);
};
const pick = (options) => (typeof options === "object" ? { bigint: options?.bigint } : undefined);

const original = { statSync: fs.statSync };
const wrap = (owner, key, make) => {
  const inner = owner[key];
  const outer = make(inner);
  for (const extra of Object.keys(inner)) outer[extra] = inner[extra];
  owner[key] = outer;
};
const soften = (owner, key, name, promises) =>
  wrap(owner, key, (inner) =>
    function (...args) {
      const told = args.at(-1);
      const callback =
        !promises && !/Sync$|^watch/.test(key) && typeof told === "function";
      const asked = callback ? args.slice(0, -1) : args;
      const instead = () => {
        if (!callback) return answer(name, asked);
        let found;
        try {
          found = answer(name, asked);
        } catch (error) {
          process.nextTick(told, error);
          return;
        }
        if (name === "exists") process.nextTick(told, found);
        else process.nextTick(told, null, found);
      };
      if (callback) {
        args = [...asked, (error, ...rest) => (denied(error) ? instead() : told(error, ...rest))];
      }
      try {
        const result = inner.apply(this, args);
        if (!promises || typeof result?.catch !== "function") return result;
        return result.catch((error) => {
          if (denied(error)) return instead();
          throw error;
        });
      } catch (error) {
        if (!denied(error)) throw error;
        return promises ? new Promise((resolve) => resolve(instead())) : instead();
      }
    },
  );
const READS = ["access", "exists", "lstat", "open", "opendir", "readdir", "readFile", "readlink"];
for (const name of [...READS, "realpath", "stat", "statfs", "watch", "watchFile"]) {
  for (const key of [name, `${name}Sync`]) {
    if (typeof fs[key] !== "function") continue;
    soften(fs, key, name, false);
    if (typeof fs[key].native === "function") soften(fs[key], "native", name, false);
  }
  // Node.js 20 and later have no promise of `exists`.
  if (typeof fs.promises[name] === "function" && name !== "watch") soften(fs.promises, name, name, true);
}

if (!network) {
  const offline = (name) =>
    Object.assign(new Error(`${name} ENETUNREACH: this program may not use the network`), {
      code: "ENETUNREACH",
      errno: numberOf("ENETUNREACH"),
      syscall: name,
    });
  const refuse = (owner, key, value) =>
    key in owner && Object.defineProperty(owner, key, { value, writable: false, configurable: false });
  const never = (name) => () => {
    throw offline(name);
  };
  const fails = function () {
    process.nextTick(() => this.destroy(offline("connect")));
    return this;
  };
  refuse(net.Socket.prototype, "connect", fails);
  for (const key of ["connect", "createConnection"]) {
    refuse(net, key, () => fails.call(new net.Socket()));
  }
  refuse(net.Server.prototype, "listen", never("listen"));
  refuse(net, "_createServerHandle", never("listen"));
  refuse(dgram, "createSocket", never("socket"));
  for (const key of ["bind", "connect", "send"]) refuse(dgram.Socket.prototype, key, never(key));
  for (const owner of [dns, dns.Resolver.prototype]) {
    for (const key of Object.getOwnPropertyNames(owner)) {
      if (!/^(lookup|resolve|reverse)/.test(key)) continue;
      refuse(owner, key, (...args) => {
        if (typeof args.at(-1) !== "function") throw offline(key);
        process.nextTick(args.at(-1), offline(key));
      });
    }
  }
  for (const owner of [dns.promises, dns.promises.Resolver.prototype]) {
    for (const key of Object.getOwnPropertyNames(owner)) {
      if (/^(lookup|resolve|reverse)/.test(key)) refuse(owner, key, async () => never(key)());
    }
  }
}

// The library most servers are written with looks for modules in a program of its own, which
// it starts with a script as text, asks `{ c: "rs", a: name }` and ends with `{ c: "e" }`.
childProcess.fork = (program, args, options) => {
  const helper = new EventEmitter();
  if (program !== "" || !String(options?.execArgv).includes("require.resolve(m.a)")) {
    throw failure("ENOENT", "this program may not start others", "spawn", program);
  }
  const cwd = path.resolve(options.cwd ?? ".");
  const library = (options.env?.NODE_PATH ?? "").split(path.delimiter).filter(Boolean);
  helper.pid = process.pid;
  helper.send = (message) => {
    if (message?.c === "e") process.nextTick(() => helper.emit("exit", 0, null));
    if (message?.c !== "rs") return true;
    let found;
    try {
      const paths = [cwd, ...library.map((folder) => path.dirname(folder))];
      found = createRequire(path.join(cwd, "_")).resolve(String(message.a), { paths });
    } catch {
      // Told below.
    }
    process.nextTick(() => helper.emit("message", { c: "r", s: found !== undefined, r: found }));
    return true;
  };
  helper.kill = () => true;
  return helper;
};

if (python) {
  childProcess.execFileSync = (program, args) => {
    const code = Array.isArray(args) ? String(args.at(-1)) : "";
    if (code.includes("json.dump(dict(path=")) {
      return JSON.stringify({ path: python.path, prefix: python.prefix });
    }
    if (code.includes("json.dump(tuple(sys.version_info")) return JSON.stringify(python.version);
    throw failure("ENOENT", "this program may not start others", "spawnSync", program);
  };
}

syncBuiltinESMExports();
