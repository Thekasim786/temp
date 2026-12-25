// The classes and constants of the `vscode` module that are only data. Written from the
// public documentation of the API (code.visualstudio.com/api); none of it is VS Code's code.
"use strict";

const path = require("node:path");

const windows = process.platform === "win32";

function check(ok, what) {
  if (!ok) throw new TypeError(`Invalid argument: ${what}`);
}

// ------------------------------------------------------------------- places in a text

class Position {
  constructor(line, character) {
    check(line >= 0 && character >= 0, "a position is never negative");
    this.line = line;
    this.character = character;
    Object.freeze(this);
  }
  compareTo(other) {
    return this.line - other.line || this.character - other.character;
  }
  isBefore(other) {
    return this.compareTo(other) < 0;
  }
  isBeforeOrEqual(other) {
    return this.compareTo(other) <= 0;
  }
  isAfter(other) {
    return this.compareTo(other) > 0;
  }
  isAfterOrEqual(other) {
    return this.compareTo(other) >= 0;
  }
  isEqual(other) {
    return this.compareTo(other) === 0;
  }
  translate(change = 0, characters = 0) {
    if (typeof change === "object") return this.translate(change.lineDelta, change.characterDelta);
    return new Position(this.line + change, this.character + characters);
  }
  with(change = this.line, character = this.character) {
    if (typeof change === "object") return this.with(change.line, change.character);
    return new Position(change, character);
  }
  static from(given) {
    return given instanceof Position ? given : new Position(given.line, given.character);
  }
}

class Range {
  constructor(a, b, c, d) {
    let start = a;
    let end = b;
    if (typeof a === "number") {
      start = new Position(a, b);
      end = new Position(c, d);
    }
    start = Position.from(start);
    end = Position.from(end);
    [this.start, this.end] = start.isAfter(end) ? [end, start] : [start, end];
  }
  get isEmpty() {
    return this.start.isEqual(this.end);
  }
  get isSingleLine() {
    return this.start.line === this.end.line;
  }
  contains(other) {
    if ("start" in other) return this.contains(other.start) && this.contains(other.end);
    return this.start.isBeforeOrEqual(other) && this.end.isAfterOrEqual(other);
  }
  isEqual(other) {
    return this.start.isEqual(other.start) && this.end.isEqual(other.end);
  }
  intersection(other) {
    const start = this.start.isAfter(other.start) ? this.start : other.start;
    const end = this.end.isBefore(other.end) ? this.end : other.end;
    return start.isAfter(end) ? undefined : new Range(start, end);
  }
  union(other) {
    const start = this.start.isBefore(other.start) ? this.start : other.start;
    const end = this.end.isAfter(other.end) ? this.end : other.end;
    return new Range(start, end);
  }
  with(change = this.start, end = this.end) {
    if ("start" in change || "end" in change) {
      return this.with(change.start ?? this.start, change.end ?? this.end);
    }
    return new Range(change, end);
  }
  static from(given) {
    if (given instanceof Range) return given;
    return new Range(Position.from(given.start), Position.from(given.end));
  }
}

class Selection extends Range {
  constructor(a, b, c, d) {
    super(a, b, c, d);
    this.anchor = typeof a === "number" ? new Position(a, b) : Position.from(a);
    this.active = typeof a === "number" ? new Position(c, d) : Position.from(b);
  }
  get isReversed() {
    return this.active.isBefore(this.anchor);
  }
}

// --------------------------------------------------------------------------- addresses

class Uri {
  constructor(scheme, authority, path, query, fragment) {
    this.scheme = scheme;
    this.authority = authority ?? "";
    this.path = path ?? "";
    this.query = query ?? "";
    this.fragment = fragment ?? "";
    // "/C:/x" and "/c:/x" are one file: one spelling, so that addresses can be compared.
    if (scheme === "file" && /^\/[A-Z]:/.test(this.path)) {
      this.path = `/${this.path[1].toLowerCase()}${this.path.slice(2)}`;
    }
  }
  get fsPath() {
    let file = this.path;
    if (this.authority && this.scheme === "file") file = `//${this.authority}${file}`;
    else if (/^\/[a-zA-Z]:/.test(file)) file = file[1].toLowerCase() + file.slice(2);
    return windows ? file.replace(/\//g, "\\") : file;
  }
  with(change) {
    const { scheme, authority, path, query, fragment } = { ...this.toParts(), ...change };
    return new Uri(scheme, authority, path, query, fragment);
  }
  toParts() {
    const { scheme, authority, path, query, fragment } = this;
    return { scheme, authority, path, query, fragment };
  }
  toString(plain) {
    if (!plain && this.text) return this.text;
    // "/" stays, everything else that means something in an address is escaped.
    const escape = (text) =>
      plain ? text : encodeURIComponent(text).replace(/%2F/g, "/").replace(/[!'()*]/g, hex);
    let text = `${this.scheme}:`;
    if (this.authority || this.scheme === "file") text += `//${escape(this.authority)}`;
    text += escape(this.path);
    if (this.query) text += `?${escape(this.query)}`;
    if (this.fragment) text += `#${escape(this.fragment)}`;
    if (!plain) Object.defineProperty(this, "text", { value: text, enumerable: false });
    return text;
  }
  toJSON() {
    return { $mid: 1, fsPath: this.fsPath, external: this.toString(), ...this.toParts() };
  }
  static file(file) {
    let given = windows ? file.replace(/\\/g, "/") : file;
    let authority = "";
    if (given.startsWith("//")) {
      const end = given.indexOf("/", 2);
      authority = given.slice(2, end < 0 ? undefined : end);
      given = end < 0 ? "/" : given.slice(end);
    }
    return new Uri("file", authority, given.startsWith("/") ? given : `/${given}`);
  }
  static parse(text) {
    const parts = /^([a-zA-Z][\w+.-]*):(?:\/\/([^/?#]*))?([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/s.exec(text);
    if (!parts) return Uri.file(text);
    const plain = (part = "") => {
      try {
        return decodeURIComponent(part);
      } catch {
        return part;
      }
    };
    const [, scheme, authority, file, query, fragment] = parts;
    return new Uri(scheme, plain(authority), plain(file), plain(query), plain(fragment));
  }
  static joinPath(base, ...parts) {
    return base.with({ path: path.posix.join(base.path || "/", ...parts) });
  }
  static from(parts) {
    return new Uri(parts.scheme, parts.authority, parts.path, parts.query, parts.fragment);
  }
  static revive(parts) {
    return parts instanceof Uri || !parts ? parts : Uri.from(parts);
  }
}
const hex = (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`;

// ---------------------------------------------------------------- events and their ends

class Disposable {
  constructor(end) {
    this.end = end;
  }
  dispose() {
    const end = this.end;
    this.end = undefined;
    return end?.();
  }
  static from(...list) {
    return new Disposable(() => list.forEach((one) => one?.dispose?.()));
  }
}

class EventEmitter {
  constructor() {
    this.listeners = new Set();
    this.event = (listener, self, disposables) => {
      const entry = { call: self ? listener.bind(self) : listener };
      this.listeners.add(entry);
      const end = new Disposable(() => this.listeners.delete(entry));
      if (Array.isArray(disposables)) disposables.push(end);
      return end;
    };
  }
  fire(value) {
    for (const { call } of [...this.listeners]) {
      // One listener that fails must not keep the others from hearing of it.
      try {
        const done = call(value);
        if (typeof done?.catch === "function") done.catch(EventEmitter.failed);
      } catch (error) {
        EventEmitter.failed(error);
      }
    }
  }
  dispose() {
    this.listeners.clear();
  }
}
EventEmitter.failed = () => {};

class CancellationError extends Error {
  constructor() {
    super("Canceled");
    this.name = "Canceled";
  }
}

class CancellationTokenSource {
  constructor(parent) {
    const emitter = new EventEmitter();
    const token = { isCancellationRequested: false };
    token.onCancellationRequested = (listener, self, list) => {
      if (!token.isCancellationRequested) return emitter.event(listener, self, list);
      const soon = setImmediate(() => listener.call(self));
      return new Disposable(() => clearImmediate(soon));
    };
    this.token = token;
    this.emitter = emitter;
    parent?.onCancellationRequested(() => this.cancel());
  }
  cancel() {
    if (this.token.isCancellationRequested) return;
    this.token.isCancellationRequested = true;
    this.emitter.fire();
    this.emitter.dispose();
  }
  dispose() {
    this.emitter.dispose();
  }
}

class FileSystemError extends Error {
  constructor(what, code = "Unknown") {
    super(what instanceof Uri ? `${code}: ${what}` : (what ?? code));
    this.name = `${code} (FileSystemError)`;
    this.code = code;
  }
  static of(error, uri) {
    const code = { ENOENT: "FileNotFound", EEXIST: "FileExists", ENOTDIR: "FileNotADirectory" };
    const more = { EISDIR: "FileIsADirectory", EACCES: "NoPermissions", EPERM: "NoPermissions" };
    const name = code[error.code] ?? more[error.code];
    return name ? new FileSystemError(uri, name) : error;
  }
}
for (const code of [
  "FileNotFound",
  "FileExists",
  "FileNotADirectory",
  "FileIsADirectory",
  "NoPermissions",
  "Unavailable",
]) {
  FileSystemError[code] = (what) => new FileSystemError(what, code);
}

// -------------------------------------------------------------------------- constants

/** Names for numbers, both ways. */
const numbers = (names, from = 0) => {
  const all = {};
  names.split(" ").forEach((name, i) => {
    all[name] = i + from;
    all[i + from] = name;
  });
  return all;
};
const flags = (names) => {
  const all = {};
  names.split(" ").forEach((name, i) => (all[name] = i ? 1 << (i - 1) : 0));
  return all;
};

const constants = {
  CodeActionTriggerKind: numbers("Invoke Automatic", 1),
  ColorThemeKind: numbers("Light Dark HighContrast HighContrastLight", 1),
  CommentMode: numbers("Editing Preview"),
  CommentThreadCollapsibleState: numbers("Collapsed Expanded"),
  CompletionItemKind: numbers(
    "Text Method Function Constructor Field Variable Class Interface Module Property Unit " +
      "Value Enum Keyword Snippet Color File Reference Folder EnumMember Constant Struct Event " +
      "Operator TypeParameter User Issue",
  ),
  CompletionItemTag: numbers("Deprecated", 1),
  CompletionTriggerKind: numbers("Invoke TriggerCharacter TriggerForIncompleteCompletions"),
  ConfigurationTarget: numbers("Global Workspace WorkspaceFolder", 1),
  DecorationRangeBehavior: numbers("OpenOpen ClosedClosed OpenClosed ClosedOpen"),
  DiagnosticSeverity: numbers("Error Warning Information Hint"),
  DiagnosticTag: numbers("Unnecessary Deprecated", 1),
  DocumentHighlightKind: numbers("Text Read Write"),
  EndOfLine: numbers("LF CRLF", 1),
  EnvironmentVariableMutatorType: numbers("Replace Append Prepend", 1),
  ExtensionKind: numbers("UI Workspace", 1),
  ExtensionMode: numbers("Production Development Test", 1),
  FilePermission: numbers("Readonly", 1),
  FileChangeType: numbers("Changed Created Deleted", 1),
  FileType: { Unknown: 0, File: 1, Directory: 2, SymbolicLink: 64 },
  FoldingRangeKind: numbers("Comment Imports Region", 1),
  IndentAction: numbers("None Indent IndentOutdent Outdent"),
  InlayHintKind: numbers("Type Parameter", 1),
  InlineCompletionTriggerKind: numbers("Invoke Automatic"),
  LanguageStatusSeverity: numbers("Information Warning Error"),
  LogLevel: numbers("Off Trace Debug Info Warning Error"),
  NotebookCellKind: numbers("Markup Code", 1),
  OverviewRulerLane: { Left: 1, Center: 2, Right: 4, Full: 7 },
  ProgressLocation: { SourceControl: 1, Window: 10, Notification: 15 },
  QuickInputButtonLocation: numbers("Title Inline Input", 1),
  QuickPickItemKind: { Separator: -1, Default: 0 },
  SignatureHelpTriggerKind: numbers("Invoke TriggerCharacter ContentChange", 1),
  StatusBarAlignment: numbers("Left Right", 1),
  SymbolKind: numbers(
    "File Module Namespace Package Class Method Property Field Constructor Enum Interface " +
      "Function Variable Constant String Number Boolean Array Object Key Null EnumMember Struct " +
      "Event Operator TypeParameter",
  ),
  SymbolTag: numbers("Deprecated", 1),
  ShellQuoting: numbers("Escape Strong Weak", 1),
  SyntaxTokenType: numbers("Other Comment String RegEx"),
  TaskPanelKind: numbers("Shared Dedicated New", 1),
  TaskRevealKind: numbers("Always Silent Never", 1),
  TaskScope: numbers("Global Workspace", 1),
  TerminalExitReason: numbers("Unknown Shutdown Process User Extension"),
  TerminalLocation: numbers("Panel Editor", 1),
  TestRunProfileKind: numbers("Run Debug Coverage", 1),
  TextDocumentChangeReason: numbers("Undo Redo", 1),
  TextDocumentSaveReason: numbers("Manual AfterDelay FocusOut", 1),
  TextEditorCursorStyle: numbers("Line Block Underline LineThin BlockOutline UnderlineThin", 1),
  TextEditorLineNumbersStyle: numbers("Off On Relative Interval"),
  TextEditorRevealType: numbers("Default InCenter InCenterIfOutsideViewport AtTop"),
  TextEditorSelectionChangeKind: numbers("Keyboard Mouse Command", 1),
  TreeItemCheckboxState: numbers("Unchecked Checked"),
  TreeItemCollapsibleState: numbers("None Collapsed Expanded"),
  UIKind: numbers("Desktop Web", 1),
  ViewColumn: {
    Active: -1,
    Beside: -2,
    ...numbers("One Two Three Four Five Six Seven Eight Nine", 1),
  },
  DebugConfigurationProviderTriggerKind: numbers("Initial Dynamic", 1),
  DebugConsoleMode: numbers("Separate MergeWithParent"),
};

// ------------------------------------------------------------------ what providers give

class TextEdit {
  constructor(range, newText) {
    this.range = Range.from(range);
    this.newText = newText ?? "";
  }
  static replace(range, text) {
    return new TextEdit(range, text);
  }
  static insert(position, text) {
    return new TextEdit(new Range(position, position), text);
  }
  static delete(range) {
    return new TextEdit(range, "");
  }
  static setEndOfLine(eol) {
    const edit = new TextEdit(new Range(0, 0, 0, 0), "");
    edit.newEol = eol;
    return edit;
  }
}

class SnippetString {
  constructor(value = "") {
    this.value = value;
    this.next = 1;
  }
  static escape(text) {
    return String(text).replace(/[$}\\]/g, "\\$&");
  }
  appendText(text) {
    this.value += SnippetString.escape(text);
    return this;
  }
  appendTabstop(number = this.next++) {
    this.value += `$${number}`;
    return this;
  }
  appendPlaceholder(value, number = this.next++) {
    this.value += `\${${number}:${this.nested(value)}}`;
    return this;
  }
  appendChoice(values, number = this.next++) {
    const list = values.map((v) => v.replace(/[|\\,]/g, "\\$&")).join(",");
    this.value += `\${${number}|${list}|}`;
    return this;
  }
  appendVariable(name, value) {
    this.value += value === undefined ? `\${${name}}` : `\${${name}:${this.nested(value)}}`;
    return this;
  }
  nested(value) {
    if (typeof value !== "function") return SnippetString.escape(value);
    const inner = new SnippetString();
    inner.next = this.next;
    value(inner);
    this.next = inner.next;
    return inner.value;
  }
}

class SnippetTextEdit {
  constructor(range, snippet) {
    this.range = range;
    this.snippet = snippet;
  }
  static replace(range, snippet) {
    return new SnippetTextEdit(range, snippet);
  }
  static insert(position, snippet) {
    return new SnippetTextEdit(new Range(position, position), snippet);
  }
}

class WorkspaceEdit {
  constructor() {
    /** In order: `{ uri, edits }` or `{ op, … }`. */
    this.steps = [];
  }
  get size() {
    return new Set(this.steps.map((step) => String(step.uri))).size;
  }
  textStep(uri) {
    let step = this.steps.find((s) => s.edits && String(s.uri) === String(uri));
    if (!step) this.steps.push((step = { uri, edits: [] }));
    return step;
  }
  replace(uri, range, text) {
    this.textStep(uri).edits.push(new TextEdit(range, text));
  }
  insert(uri, position, text) {
    this.replace(uri, new Range(position, position), text);
  }
  delete(uri, range) {
    this.replace(uri, range, "");
  }
  has(uri) {
    return this.steps.some((step) => String(step.uri) === String(uri));
  }
  set(uri, edits) {
    this.steps = this.steps.filter((s) => !s.edits || String(s.uri) !== String(uri));
    // An edit may come with something said about it.
    if (edits) this.textStep(uri).edits = edits.map((e) => (Array.isArray(e) ? e[0] : e));
  }
  get(uri) {
    return this.steps.find((s) => s.edits && String(s.uri) === String(uri))?.edits ?? [];
  }
  entries() {
    return this.steps.filter((s) => s.edits).map((s) => [s.uri, s.edits]);
  }
  createFile(uri, options = {}) {
    this.steps.push({ op: "create", uri, options });
  }
  deleteFile(uri, options = {}) {
    this.steps.push({ op: "delete", uri, options });
  }
  renameFile(uri, newUri, options = {}) {
    this.steps.push({ op: "rename", uri, newUri, options });
  }
}

class MarkdownString {
  constructor(value = "", supportThemeIcons = false) {
    this.value = value;
    this.supportThemeIcons = supportThemeIcons;
  }
  appendText(text) {
    this.value += text.replace(/[\\`*_{}[\]()#+\-!~<>|]/g, "\\$&").replace(/\n/g, "\n\n");
    return this;
  }
  appendMarkdown(text) {
    this.value += text;
    return this;
  }
  appendCodeblock(code, language = "") {
    this.value += `\n\`\`\`${language}\n${code}\n\`\`\`\n`;
    return this;
  }
}

class CodeActionKind {
  constructor(value) {
    this.value = value;
  }
  append(part) {
    return new CodeActionKind(this.value ? `${this.value}.${part}` : part);
  }
  contains(other) {
    return !this.value || other.value === this.value || other.value.startsWith(`${this.value}.`);
  }
  intersects(other) {
    return this.contains(other) || other.contains(this);
  }
}
for (const [name, value] of Object.entries({
  Empty: "",
  QuickFix: "quickfix",
  Refactor: "refactor",
  RefactorExtract: "refactor.extract",
  RefactorInline: "refactor.inline",
  RefactorMove: "refactor.move",
  RefactorRewrite: "refactor.rewrite",
  Source: "source",
  SourceOrganizeImports: "source.organizeImports",
  SourceFixAll: "source.fixAll",
  Notebook: "notebook",
})) {
  CodeActionKind[name] = new CodeActionKind(value);
}

class Location {
  constructor(uri, place) {
    this.uri = uri;
    this.range = place && ("start" in place ? Range.from(place) : new Range(place, place));
  }
}

class Diagnostic {
  constructor(range, message, severity = 0) {
    this.range = Range.from(range);
    this.message = message;
    this.severity = severity;
  }
}

class Hover {
  constructor(contents, range) {
    this.contents = Array.isArray(contents) ? contents : [contents];
    this.range = range;
  }
}

class CompletionItem {
  constructor(label, kind) {
    this.label = label;
    this.kind = kind;
  }
}

class SymbolInformation {
  constructor(name, kind, container, place, uri) {
    this.name = name;
    this.kind = kind;
    this.containerName = typeof container === "string" ? container : "";
    this.location = place instanceof Location ? place : new Location(uri, place ?? container);
  }
}

/** A class that only keeps what its constructor is given, under these names. */
const record = (names, defaults = {}) => {
  const list = names.split(" ").filter(Boolean);
  return class {
    constructor(...given) {
      for (const key in defaults) this[key] = structuredClone(defaults[key]);
      list.forEach((name, i) => {
        if (given[i] !== undefined || !(name in this)) this[name] = given[i];
      });
    }
  };
};

class ThemeIcon {
  constructor(id, color) {
    this.id = id;
    this.color = color;
  }
}
ThemeIcon.File = new ThemeIcon("file");
ThemeIcon.Folder = new ThemeIcon("folder");

class RelativePattern {
  constructor(base, pattern) {
    this.baseUri = typeof base === "string" ? Uri.file(base) : (base.uri ?? base);
    this.pattern = pattern;
  }
  get base() {
    return this.baseUri.fsPath;
  }
}

class TreeItem {
  constructor(label, collapsibleState = 0) {
    if (label instanceof Uri) this.resourceUri = label;
    else this.label = label;
    this.collapsibleState = collapsibleState;
  }
}

/** What a task is, by the documented constructors; the host reads it when it is run. */
class Task {
  constructor(definition, ...rest) {
    // The older form has no scope: (definition, name, source, execution, problemMatchers).
    if (typeof rest[0] === "string") rest.unshift(undefined);
    const [scope, name, source, execution, problemMatchers] = rest;
    Object.assign(this, { definition, scope, name, source, execution });
    this.problemMatchers = problemMatchers === undefined ? [] : [problemMatchers].flat();
    this.isBackground = false;
    this.presentationOptions = {};
    this.runOptions = {};
    this.group = undefined;
    this.detail = undefined;
  }
}

/** `(commandLine, options)` or `(command, args, options)`. */
class ShellExecution {
  constructor(command, ...rest) {
    if (Array.isArray(rest[0])) [this.command, this.args, this.options] = [command, ...rest];
    else [this.commandLine, this.options] = [command, rest[0]];
  }
}

/** `(process, options)` or `(process, args, options)`. */
class ProcessExecution {
  constructor(process, ...rest) {
    this.process = process;
    if (!Array.isArray(rest[0])) rest.unshift([]);
    [this.args, this.options] = rest;
  }
}

class TaskGroup {
  constructor(id, label) {
    this.id = id;
    this.label = label;
    this.isDefault = undefined;
  }
}

/** Breakpoints, as `vscode.debug.breakpoints` gives them and `addBreakpoints` takes them. */
let breakpoints = 0;
class Breakpoint {
  constructor(enabled, condition, hitCondition, logMessage) {
    this.id = `bp-${process.pid}-${++breakpoints}`;
    this.enabled = enabled ?? true;
    this.condition = condition;
    this.hitCondition = hitCondition;
    this.logMessage = logMessage;
  }
}
class SourceBreakpoint extends Breakpoint {
  constructor(location, ...rest) {
    super(...rest);
    this.location = location;
  }
}
class FunctionBreakpoint extends Breakpoint {
  constructor(functionName, ...rest) {
    super(...rest);
    this.functionName = functionName;
  }
}

class SemanticTokensLegend {
  constructor(tokenTypes, tokenModifiers = []) {
    this.tokenTypes = tokenTypes;
    this.tokenModifiers = tokenModifiers;
  }
}
class SemanticTokensBuilder {
  push() {}
  build() {
    return { data: new Uint32Array() };
  }
}

const classes = {
  Breakpoint,
  CallHierarchyIncomingCall: record("from fromRanges"),
  CallHierarchyItem: record("kind name detail uri range selectionRange"),
  CallHierarchyOutgoingCall: record("to fromRanges"),
  CancellationError,
  CancellationTokenSource,
  CodeAction: record("title kind"),
  CodeActionKind,
  CodeLens: class extends record("range command") {
    get isResolved() {
      return !!this.command;
    }
  },
  Color: record("red green blue alpha"),
  ColorInformation: record("range color"),
  ColorPresentation: record("label"),
  CompletionItem,
  CompletionList: record("items isIncomplete", { items: [], isIncomplete: false }),
  CustomExecution: record("callback"),
  DataTransfer: Map,
  DataTransferItem: record("value"),
  DebugAdapterExecutable: record("command args options"),
  DebugAdapterInlineImplementation: record("implementation"),
  DebugAdapterNamedPipeServer: record("path"),
  DebugAdapterServer: record("port host"),
  Diagnostic,
  DiagnosticRelatedInformation: record("location message"),
  Disposable,
  DocumentDropEdit: record("insertText title kind"),
  DocumentHighlight: record("range kind", { kind: 0 }),
  DocumentLink: record("range target"),
  DocumentSymbol: record("name detail kind range selectionRange", { children: [] }),
  EvaluatableExpression: record("range expression"),
  EventEmitter,
  FileDecoration: record("badge tooltip color"),
  FileSystemError,
  FoldingRange: record("start end kind"),
  FunctionBreakpoint,
  Hover,
  InlayHint: record("position label kind"),
  InlayHintLabelPart: record("value"),
  InlineCompletionItem: record("insertText range command"),
  InlineCompletionList: record("items"),
  InlineValueText: record("range text"),
  LinkedEditingRanges: record("ranges wordPattern"),
  Location,
  MarkdownString,
  NotebookCellData: record("kind value languageId"),
  NotebookCellOutput: record("items metadata"),
  NotebookCellOutputItem: record("data mime"),
  NotebookData: record("cells"),
  NotebookRange: record("start end"),
  ParameterInformation: record("label documentation"),
  Position,
  ProcessExecution,
  Range,
  RelativePattern,
  Selection,
  SelectionRange: record("range parent"),
  SemanticTokens: record("data resultId"),
  SemanticTokensBuilder,
  SemanticTokensLegend,
  ShellExecution,
  SignatureHelp: record("", { signatures: [], activeSignature: 0, activeParameter: 0 }),
  SignatureInformation: record("label documentation", { parameters: [] }),
  SnippetString,
  SnippetTextEdit,
  SourceBreakpoint,
  SymbolInformation,
  TabInputCustom: record("uri viewType"),
  TabInputNotebook: record("uri notebookType"),
  TabInputNotebookDiff: record("original modified notebookType"),
  TabInputTerminal: record(""),
  TabInputText: record("uri"),
  TabInputTextDiff: record("original modified"),
  TabInputWebview: record("viewType"),
  Task,
  TaskGroup,
  TerminalLink: record("startIndex length tooltip"),
  TerminalProfile: record("options"),
  TestMessage: record("message"),
  TestRunRequest: record("include exclude profile"),
  TestTag: record("id"),
  TextEdit,
  ThemeColor: record("id"),
  ThemeIcon,
  TreeItem,
  TypeHierarchyItem: record("kind name detail uri range selectionRange"),
  Uri,
  WorkspaceEdit,
};
for (const [name, id] of [
  ["Clean", "clean"],
  ["Build", "build"],
  ["Rebuild", "rebuild"],
  ["Test", "test"],
]) {
  classes.TaskGroup[name] = new classes.TaskGroup(id, name);
}
for (const [name, type] of Object.entries(classes)) {
  if (!type.name || type.name === "") Object.defineProperty(type, "name", { value: name });
}

module.exports = { ...classes, ...constants };
