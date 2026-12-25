// Text editors and the decorations extensions draw in them.
"use strict";

const {
  Range,
  Selection,
  SnippetString,
  TextEditorRevealType,
  ThemeColor,
  WorkspaceEdit,
} = require("./types.cjs");

/** Most ranges drawn for one kind of decoration in one file. */
const MOST = 5_000;

const NAMES = {
  black: "#000000", blue: "#0000ff", brown: "#a52a2a", crimson: "#dc143c", cyan: "#00ffff",
  darkgray: "#a9a9a9", darkgrey: "#a9a9a9", gold: "#ffd700", gray: "#808080", green: "#008000",
  grey: "#808080", lightblue: "#add8e6", lightgray: "#d3d3d3", lightgreen: "#90ee90",
  lightgrey: "#d3d3d3", lime: "#00ff00", magenta: "#ff00ff", navy: "#000080", orange: "#ffa500",
  pink: "#ffc0cb", purple: "#800080", red: "#ff0000", tomato: "#ff6347", violet: "#ee82ee",
  white: "#ffffff", yellow: "#ffff00",
};

const byte = (n) => Math.round(Math.min(Math.max(n, 0), 255)).toString(16).padStart(2, "0");

/** A color as `#rrggbbaa`, or the name of one of the theme's; undefined for others. */
function color(given) {
  if (given instanceof ThemeColor) return typeof given.id === "string" ? given.id : undefined;
  if (typeof given !== "string") return undefined;
  const text = given.trim().toLowerCase();
  const hex = /^#([0-9a-f]{3,8})$/.exec(NAMES[text] ?? text)?.[1];
  if (hex?.length === 3 || hex?.length === 4) {
    return `#${[...hex].map((c) => c + c).join("")}`.padEnd(9, "f");
  }
  if (hex?.length === 6 || hex?.length === 8) return `#${hex}`.padEnd(9, "f");
  const call = /^(rgb|hsl)a?\(([^()]*)\)$/.exec(text);
  if (!call) return undefined;
  const parts = call[2].split(/[\s,/]+/).filter(Boolean);
  const number = (part, whole) =>
    part?.endsWith("%") ? (parseFloat(part) / 100) * whole : parseFloat(part);
  const alpha = parts[3] === undefined ? 1 : number(parts[3], 1);
  let channels = parts.slice(0, 3).map((part) => number(part, 255));
  if (call[1] === "hsl") {
    const [h, s, l] = [parseFloat(parts[0]), number(parts[1], 1), number(parts[2], 1)];
    channels = [0, 8, 4].map((n) => {
      const k = (n + h / 30) % 12;
      return 255 * (l - s * Math.min(l, 1 - l) * Math.max(-1, Math.min(k - 3, 9 - k, 1)));
    });
  }
  if (channels.length < 3 || [...channels, alpha].some(Number.isNaN)) return undefined;
  return `#${channels.map(byte).join("")}${byte(alpha * 255)}`;
}

/** What of a decoration's look can be drawn here. */
function look(options, dark) {
  const all = { ...options, ...(dark ? options.dark : options.light) };
  const border = /(#[0-9a-f]+|(?:rgb|hsl)a?\([^)]*\)|\b[a-z]+)\s*$/i.exec(all.border ?? "")?.[1];
  const after = all.after?.contentText;
  return {
    background: color(all.backgroundColor),
    color: color(all.color),
    border: color(all.borderColor) ?? color(border),
    wholeLine: all.isWholeLine || undefined,
    after: typeof after === "string" ? after : undefined,
    afterColor: color(all.after?.color),
  };
}

let nextType = 1;

class DecorationType {
  constructor(options, host) {
    this.key = `decoration${nextType++}`;
    this.options = options ?? {};
    this.host = host;
    /** The files it is drawn in. */
    this.files = new Set();
  }
  dispose() {
    for (const file of this.files) this.host.decorate(this, file, []);
    this.files.clear();
  }
}

class TextEditor {
  constructor(document, host) {
    this.document = document;
    this.host = host;
    this.places = [new Selection(0, 0, 0, 0)];
    this.shown = [new Range(0, 0, 0, 0)];
    this.viewColumn = 1;
    this.style = { tabSize: 4, insertSpaces: true, cursorStyle: 1, lineNumbers: 1 };
  }

  /** Takes what the editor says of it; gives what is different. */
  update({ selections, visible, tabSize, insertSpaces }) {
    const same = (a, b) => a.length === b.length && a.every((one, i) => one.isEqual(b[i]));
    const places = selections.map(([a, b, c, d]) => new Selection(a, b, c, d));
    const directed = (all) => all.map((one) => `${one.isReversed}`).join();
    const moved = !same(places, this.places) || directed(places) !== directed(this.places);
    const shown = [new Range(visible[0], 0, visible[1], 0)];
    const scrolled = !same(shown, this.shown);
    const styled = tabSize !== this.style.tabSize || insertSpaces !== this.style.insertSpaces;
    this.places = places;
    this.shown = shown;
    Object.assign(this.style, { tabSize, insertSpaces });
    return { moved, scrolled, styled };
  }

  get selections() {
    return this.places;
  }
  set selections(places) {
    this.places = places.map((one) => new Selection(one.anchor, one.active));
    this.select();
  }
  get selection() {
    return this.places[0];
  }
  set selection(place) {
    this.selections = [place];
  }
  get visibleRanges() {
    return this.shown;
  }
  get options() {
    return { ...this.style };
  }
  set options(_) {
    this.host.missing(undefined, "changing how an editor shows its text");
  }

  select(reveal) {
    this.host
      .request("knurl/select", {
        uri: this.document.address,
        version: this.document.version,
        selections: this.places.map(({ anchor, active }) => [
          anchor.line,
          anchor.character,
          active.line,
          active.character,
        ]),
        reveal,
      })
      .catch(() => {});
  }

  revealRange(range, type = TextEditorRevealType.Default) {
    this.host
      .request("knurl/reveal", { uri: this.document.address, line: range.start.line, type })
      .catch(() => {});
  }

  async edit(change) {
    const { document } = this;
    const edit = new WorkspaceEdit();
    // Made even if nothing is changed, so that `edits` is always there.
    const { edits } = edit.textStep(document.uri);
    change({
      replace: (place, text) => {
        const range = "start" in place ? place : new Range(place, place);
        edit.replace(document.uri, document.validateRange(range), text);
      },
      insert: (position, text) => edit.insert(document.uri, position, text),
      delete: (range) => edit.delete(document.uri, range),
      setEndOfLine: () => {},
    });
    return edits.length === 0 || this.host.applyEdit(edit);
  }

  async insertSnippet(snippet, place) {
    const places = [place ?? this.places].flat();
    const ranges = places.map((one) => ("start" in one ? one : new Range(one, one)));
    return this.host.request("knurl/snippet", {
      uri: this.document.address,
      version: this.document.version,
      ranges: ranges.map(({ start, end }) => ({ start, end })),
      text: snippet instanceof SnippetString ? snippet.value : String(snippet),
    });
  }

  setDecorations(type, places) {
    const file = this.document.address;
    if (!(type instanceof DecorationType) || (!places.length && !type.files.has(file))) return;
    if (places.length) type.files.add(file);
    else type.files.delete(file);
    const dark = this.host.dark;
    const ranges = places.slice(0, MOST).map((one) => {
      const range = Range.from(one.range ?? one);
      const { start, end } = range;
      const own = one.renderOptions && look(one.renderOptions, dark);
      return [start.line, start.character, end.line, end.character, own?.after, own?.afterColor];
    });
    this.host.decorate(type, file, ranges, look(type.options, dark));
  }

  show() {
    this.host.request("knurl/open", { uri: this.document.address }).catch(() => {});
  }
  hide() {}
}

module.exports = { DecorationType, TextEditor, color };
