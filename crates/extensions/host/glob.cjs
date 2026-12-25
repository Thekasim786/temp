// Glob patterns of the API: `**/*.{ts,js}`, `src/?.[ch]`.
"use strict";

const path = require("node:path");
const { RelativePattern } = require("./types.cjs");

const windows = process.platform === "win32";
const slashes = (file) => (windows ? file.replace(/\\/g, "/") : file);
const known = new Map();

function source(glob) {
  let out = "";
  let braces = 0;
  for (let i = 0; i < glob.length; i++) {
    const c = glob[i];
    if (c === "*" && glob[i + 1] === "*") {
      while (glob[i + 1] === "*") i++;
      if (glob[i + 1] === "/") {
        i++;
        out += "(?:[^/]+/)*";
      } else out += ".*";
    } else if (c === "*") out += "[^/]*";
    else if (c === "?") out += "[^/]";
    else if (c === "{") {
      braces++;
      out += "(?:";
    } else if (c === "}" && braces) {
      braces--;
      out += ")";
    } else if (c === "," && braces) out += "|";
    else if (c === "[" && glob.indexOf("]", i + 2) > 0) {
      const end = glob.indexOf("]", i + 2);
      const inside = glob.slice(i + 1, end).replace(/[\\[]/g, "\\$&");
      out += `[${inside.replace(/^[!^]/, "^")}]`;
      i = end;
    } else out += c.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&");
  }
  return out + ")".repeat(braces);
}

function expression(glob) {
  let found = known.get(glob);
  if (!found) {
    found = new RegExp(`^${source(slashes(glob))}$`, windows ? "is" : "s");
    if (known.size > 500) known.clear();
    known.set(glob, found);
  }
  return found;
}

/** Whether `pattern` is for `file` in the folder `root`. */
function matches(pattern, file, root) {
  let base = root;
  let glob = pattern;
  if (pattern instanceof RelativePattern || typeof pattern === "object") {
    base = pattern.baseUri?.fsPath ?? pattern.base;
    glob = pattern.pattern;
  }
  if (path.isAbsolute(glob)) return expression(glob).test(slashes(file));
  const inside = base === undefined ? file : path.relative(base, file);
  if (inside.startsWith("..") || path.isAbsolute(inside)) {
    return base === root && expression(glob).test(slashes(file));
  }
  return expression(glob).test(slashes(inside));
}

module.exports = { matches, slashes };
