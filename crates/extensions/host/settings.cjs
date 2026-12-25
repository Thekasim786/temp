// `workspace.getConfiguration`: the user's settings over what extensions declare.
"use strict";

/** What extensions read of the editor's own settings when the user set nothing. */
const EDITOR = {
  "editor.tabSize": 4,
  "editor.insertSpaces": true,
  "editor.detectIndentation": true,
  "editor.formatOnSave": false,
  "editor.fontSize": 14,
  "editor.fontFamily": "monospace",
  "editor.wordWrap": "off",
  "editor.quickSuggestions": { other: "on", comments: "off", strings: "off" },
  "editor.rulers": [],
  "files.eol": "auto",
  "files.encoding": "utf8",
  "files.autoSave": "off",
  "files.exclude": { "**/.git": true, "**/.svn": true, "**/.hg": true, "**/.DS_Store": true },
  "files.associations": {},
  "files.insertFinalNewline": false,
  "files.trimTrailingWhitespace": false,
  "search.exclude": { "**/node_modules": true, "**/bower_components": true },
  "http.proxy": "",
  "http.proxyStrictSSL": true,
};

const isMap = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const unsafe = new Set(["__proto__", "constructor", "prototype"]);

/** Puts `value` in `tree` at the dotted `key`. */
function put(tree, key, value) {
  const parts = key.split(".");
  if (parts.length > 32 || parts.some((part) => unsafe.has(part))) return;
  let at = tree;
  for (const part of parts.slice(0, -1)) at = isMap(at[part]) ? at[part] : (at[part] = {});
  const last = parts.at(-1);
  // Settings may be written as a map inside a map as well as with dots.
  if (isMap(value) && isMap(at[last])) {
    for (const [inner, more] of Object.entries(value)) {
      if (!unsafe.has(inner)) at[last][inner] = more;
    }
  } else at[last] = isMap(value) ? structuredClone(value) : value;
}

const look = (tree, key) =>
  key === undefined || key === ""
    ? tree
    : key.split(".").reduce((at, part) => (isMap(at) && Object.hasOwn(at, part) ? at[part] : undefined), tree);

class Settings {
  constructor(user) {
    this.declared = { ...EDITOR };
    this.set(user);
  }

  set(user) {
    this.user = isMap(user) ? user : {};
    this.trees = new Map();
  }

  /** Adds the settings an extension declares in its manifest. */
  declare(contributed) {
    for (const part of [contributed].flat()) {
      for (const [key, setting] of Object.entries(part?.properties ?? {})) {
        this.declared[key] = setting?.default ?? this.empty(setting?.type);
      }
    }
    this.trees.clear();
  }

  empty(type) {
    const one = Array.isArray(type) ? type[0] : type;
    return { string: "", number: 0, integer: 0, boolean: false, array: [], object: {} }[one] ?? null;
  }

  /** All settings together, for a language if one is given. */
  tree(language = "") {
    let tree = this.trees.get(language);
    if (tree) return tree;
    tree = {};
    for (const [key, value] of Object.entries(this.declared)) put(tree, key, value);
    for (const [key, value] of Object.entries(this.user)) if (key[0] !== "[") put(tree, key, value);
    if (language) {
      const own = this.user[`[${language}]`];
      for (const [key, value] of Object.entries(isMap(own) ? own : {})) put(tree, key, value);
    }
    this.trees.set(language, tree);
    return tree;
  }

  get(key, language) {
    const found = look(this.tree(language), key);
    return typeof found === "object" ? structuredClone(found) : found;
  }

  /** The object `getConfiguration` gives; `update` is asked to change the user's file. */
  section(section, language, update) {
    const full = (key) => (section ? (key ? `${section}.${key}` : section) : key);
    const own = {
      get: (key, otherwise) => this.get(full(key), language) ?? otherwise,
      has: (key) => this.get(full(key), language) !== undefined,
      inspect: (key) => {
        const user = {};
        for (const [name, value] of Object.entries(this.user)) put(user, name, value);
        return {
          key: full(key),
          defaultValue: this.declared[full(key)],
          globalValue: look(user, full(key)),
          languageIds: [],
        };
      },
      update: (key, value) => update(full(key), value),
    };
    const values = this.get(section, language);
    // The settings can be read as properties too, but never in place of the functions.
    return Object.freeze({ ...(isMap(values) ? values : {}), ...own });
  }

  /** Takes the user's new settings; gives a function that tells what they changed. */
  replace(user) {
    const [before, after] = [this.tree(), (this.set(user), this.tree())];
    const changed = (key) => JSON.stringify(look(before, key)) !== JSON.stringify(look(after, key));
    return { affectsConfiguration: changed };
  }
}

module.exports = { Settings };
