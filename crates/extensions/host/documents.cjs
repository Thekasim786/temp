// The open documents, kept up to date by the editor.
"use strict";

const { Position, Range, Uri, EndOfLine } = require("./types.cjs");

const WORD = /(-?\d*\.\d\w*)|([^`~!@#%^&*()\-=+[{\]}\\|;:'",.<>/?\s]+)/g;

class TextLine {
  constructor(lineNumber, text, last) {
    this.lineNumber = lineNumber;
    this.text = text;
    this.last = last;
  }
  get range() {
    return new Range(this.lineNumber, 0, this.lineNumber, this.text.length);
  }
  get rangeIncludingLineBreak() {
    return this.last ? this.range : new Range(this.lineNumber, 0, this.lineNumber + 1, 0);
  }
  get firstNonWhitespaceCharacterIndex() {
    return /^\s*/.exec(this.text)[0].length;
  }
  get isEmptyOrWhitespace() {
    return this.firstNonWhitespaceCharacterIndex === this.text.length;
  }
}

class TextDocument {
  constructor({ uri, languageId, version, text }, save) {
    /** As the editor writes it: what it is told back. */
    this.address = uri;
    this.uri = Uri.parse(uri);
    this.fileName = this.uri.fsPath;
    this.languageId = languageId;
    this.version = version;
    this.lines = text.split("\n");
    /** Where lines start; correct for the first ones, and worked out as needed. */
    this.starts = [0];
    this.isDirty = false;
    this.isClosed = false;
    this.isUntitled = false;
    this.eol = EndOfLine.LF;
    this.encoding = "utf8";
    this.save = () => save(this);
  }

  get lineCount() {
    return this.lines.length;
  }

  lineAt(at) {
    const line = typeof at === "number" ? at : at.line;
    if (!(line >= 0 && line < this.lines.length)) throw new Error("Illegal value for `line`");
    return new TextLine(line, this.lines[line], line === this.lines.length - 1);
  }

  start(line) {
    for (let n = this.starts.length; n <= line; n++) {
      this.starts.push(this.starts[n - 1] + this.lines[n - 1].length + 1);
    }
    return this.starts[line];
  }

  offsetAt(position) {
    const { line, character } = this.validatePosition(position);
    return this.start(line) + character;
  }

  positionAt(offset) {
    const wanted = Math.max(0, Math.floor(offset));
    this.start(this.lines.length - 1);
    let [low, high] = [0, this.lines.length - 1];
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (this.starts[middle] <= wanted) low = middle;
      else high = middle - 1;
    }
    return new Position(low, Math.min(wanted - this.starts[low], this.lines[low].length));
  }

  getText(range) {
    if (!range) return this.lines.join("\n");
    const { start, end } = this.validateRange(range);
    if (start.line === end.line) return this.lines[start.line].slice(start.character, end.character);
    const lines = this.lines.slice(start.line, end.line + 1);
    lines[0] = lines[0].slice(start.character);
    lines[lines.length - 1] = lines[lines.length - 1].slice(0, end.character);
    return lines.join("\n");
  }

  validatePosition(position) {
    const { line, character } = position;
    if (line < 0) return new Position(0, 0);
    if (line >= this.lines.length) {
      return new Position(this.lines.length - 1, this.lines.at(-1).length);
    }
    const right = Math.min(Math.max(character, 0), this.lines[line].length);
    return right === character ? Position.from(position) : new Position(line, right);
  }

  all() {
    return new Range(0, 0, this.lines.length - 1, this.lines.at(-1).length);
  }

  validateRange(range) {
    return new Range(this.validatePosition(range.start), this.validatePosition(range.end));
  }

  getWordRangeAtPosition(position, pattern) {
    const { line, character } = this.validatePosition(position);
    const flags = pattern ? [...new Set(`${pattern.flags}g`)].join("").replace("y", "") : "";
    const words = pattern ? new RegExp(pattern.source, flags) : WORD;
    words.lastIndex = 0;
    const text = this.lines[line];
    for (let found; (found = words.exec(text)); ) {
      const end = found.index + found[0].length;
      if (found.index > character) return undefined;
      if (end >= character && found[0]) return new Range(line, found.index, line, end);
      if (!found[0]) words.lastIndex++;
    }
    return undefined;
  }

  /** Makes a change of the protocol; gives it as the API tells it. */
  change({ range, text }, told) {
    const whole = new Range(0, 0, this.lines.length, 0);
    const { start, end } = this.validateRange(range ? Range.from(range) : whole);
    const change = told && {
      range: new Range(start, end),
      rangeOffset: this.offsetAt(start),
      rangeLength: this.offsetAt(end) - this.offsetAt(start),
      text,
    };
    const added = text.split("\n");
    added[0] = this.lines[start.line].slice(0, start.character) + added[0];
    added[added.length - 1] += this.lines[end.line].slice(end.character);
    const removed = end.line - start.line + 1;
    if (added.length === 1 && removed === 1) this.lines[start.line] = added[0];
    // `splice` takes each line as an argument, and there is a most of those.
    else if (added.length < 10_000) this.lines.splice(start.line, removed, ...added);
    else this.lines = this.lines.slice(0, start.line).concat(added, this.lines.slice(end.line + 1));
    this.starts.length = Math.min(this.starts.length, start.line + 1);
    return change;
  }
}

module.exports = { TextDocument };
