// What extensions keep between two starts: `globalState` and `workspaceState`.
"use strict";

const fs = require("node:fs");
const path = require("node:path");

/** Largest file of one extension. */
const LARGEST = 32 * 1024 * 1024;
const all = new Set();

/** The text of `file`, if it has at most `most` bytes; throws otherwise. */
function readAtMost(file, most) {
  const fd = fs.openSync(file, "r");
  try {
    // One byte more than allowed tells a file that is too large, even one still growing.
    const bytes = Buffer.alloc(Math.min(fs.fstatSync(fd).size, most) + 1);
    let filled = 0;
    while (filled < bytes.length) {
      const got = fs.readSync(fd, bytes, filled, bytes.length - filled, null);
      if (got === 0) break;
      filled += got;
    }
    if (filled > most) throw new Error("too large");
    return bytes.toString("utf8", 0, filled);
  } finally {
    fs.closeSync(fd);
  }
}

class Memento {
  constructor(file) {
    this.file = file;
    this.values = undefined;
    this.timer = undefined;
    all.add(this);
  }

  /** Read when it is first asked for. */
  read() {
    if (this.values) return this.values;
    let read;
    try {
      read = JSON.parse(readAtMost(this.file, LARGEST));
    } catch {
      // Not there yet, not whole, or larger than one we write: the extension starts afresh.
    }
    this.values = new Map(Object.entries(read && typeof read === "object" ? read : {}));
    return this.values;
  }

  keys() {
    return [...this.read().keys()];
  }

  get(key, otherwise) {
    const value = this.read().get(key);
    return value === undefined ? otherwise : value;
  }

  async update(key, value) {
    if (value === undefined) this.read().delete(key);
    else this.read().set(key, value);
    this.timer ??= setTimeout(() => this.write(), 200);
  }

  setKeysForSync() {}

  /** Whole or not at all: written beside the file, then moved there. */
  write() {
    clearTimeout(this.timer);
    this.timer = undefined;
    const text = JSON.stringify(Object.fromEntries(this.values));
    if (text.length > LARGEST) throw new Error("the extension wants to keep too much");
    fs.mkdirSync(path.dirname(this.file), { recursive: true });
    const beside = `${this.file}.new`;
    fs.writeFileSync(beside, text);
    fs.renameSync(beside, this.file);
  }

  static writeAll() {
    for (const one of all) {
      if (!one.timer) continue;
      try {
        one.write();
      } catch {
        // The program is ending; there is no one left to tell.
      }
    }
  }
}

module.exports = { Memento };
