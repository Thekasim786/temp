// `vscode.languages`: what extensions provide for files, as answers of the Language Server
// Protocol. The editor already asks language servers these questions, so to it this program
// is one more server beside a file's own.
"use strict";

const {
  CompletionList,
  Disposable,
  EventEmitter,
  Location,
  MarkdownString,
  Position,
  Range,
  SnippetString,
  Uri,
} = require("./types.cjs");
const { matches } = require("./glob.cjs");

/** Most completions given in one answer. */
const MOST = 20_000;
/** Most code actions remembered until the user picks one. */
const ACTIONS = 500;
/** How many code lenses one provider may show in a file. */
const LENSES = 1000;
/** The one command the editor is told of: code actions run theirs through it. */
const RUN = "knurl.runCodeAction";

const list = (value) => (value === undefined || value === null ? [] : [value].flat());

/** How well a selector fits a document: 0 for not at all. */
function match(selector, document, root) {
  if (Array.isArray(selector)) return Math.max(0, ...selector.map((s) => match(s, document, root)));
  if (typeof selector === "string") return match({ language: selector }, document, root);
  if (!selector) return 0;
  const { language, scheme, pattern, notebookType } = selector;
  if (notebookType) return 0;
  let best = 0;
  for (const [wanted, is] of [
    [scheme, document.uri.scheme],
    [language, document.languageId],
  ]) {
    if (wanted === undefined || wanted === null) continue;
    if (wanted === is) best = 10;
    else if (wanted === "*") best = Math.max(best, 5);
    else return 0;
  }
  if (pattern) return matches(pattern, document.fileName, root) ? 10 : 0;
  return best;
}

// ------------------------------------------------------------------- to the protocol

const kindOf = (kind) => (typeof kind === "number" ? kind + 1 : undefined);

function markdown(content) {
  if (content === undefined || content === null) return "";
  if (typeof content === "string") return content;
  if (content instanceof MarkdownString || content.language === undefined) return content.value ?? "";
  return `\`\`\`${content.language}\n${content.value}\n\`\`\``;
}

const plainText = (content) => (content === undefined ? undefined : { kind: "markdown", value: markdown(content) });

const locations = (found) =>
  list(found).map((one) => ({
    uri: String(one.targetUri ?? one.uri),
    range: one.targetSelectionRange ?? one.targetRange ?? one.range,
  }));

const textEdits = (edits) =>
  list(edits)
    .filter((edit) => edit.newEol === undefined)
    .map(({ range, newText, snippet }) => ({
      range: Range.from(range),
      newText: newText ?? snippet.value,
    }));

function completion(item, document, position) {
  const label = typeof item.label === "string" ? { label: item.label } : item.label;
  const given = item.insertText ?? label.label;
  const snippet = given instanceof SnippetString;
  const out = {
    label: label.label,
    kind: kindOf(item.kind),
    detail: item.detail,
    sortText: item.sortText,
    filterText: item.filterText,
    preselect: item.preselect,
    tags: item.tags,
  };
  if (label.description || label.detail) {
    out.labelDetails = { detail: label.detail, description: label.description };
  }
  const newText = item.textEdit?.newText ?? (snippet ? given.value : given);
  const range = item.textEdit?.range ?? item.range?.inserting ?? item.range;
  if (range) {
    // The editor puts the text before the cursor, so what follows it stays.
    const { start, end } = Range.from(range);
    out.textEdit = { range: { start, end: end.isAfter(position) ? position : end }, newText };
  } else out.insertText = newText;
  if (snippet) out.insertTextFormat = 2;
  if (item.additionalTextEdits) out.additionalTextEdits = textEdits(item.additionalTextEdits);
  return out;
}

function symbol(one, document) {
  if (one.location) {
    const { name, kind, containerName, location } = one;
    const range = location.range ?? new Range(0, 0, 0, 0);
    return {
      name,
      kind: kindOf(kind),
      containerName,
      location: { uri: String(location.uri ?? document?.uri), range },
    };
  }
  const { name, detail, kind, range, selectionRange, children } = one;
  const inner = list(children).map((child) => symbol(child, document));
  return { name: name || "?", detail, kind: kindOf(kind), range, selectionRange, children: inner };
}

function diagnostic(one) {
  const code = one.code !== null && typeof one.code === "object" ? one.code.value : one.code;
  return {
    range: Range.from(one.range),
    message: String(one.message),
    severity: (one.severity ?? 0) + 1,
    source: one.source,
    code,
    tags: one.tags,
  };
}

/** `address` gives a document's version if it is open. */
function workspaceEdit(edit, opened) {
  const documentChanges = edit.steps.map((step) => {
    if (step.edits) {
      const uri = String(step.uri);
      const version = opened(uri)?.version ?? null;
      return { textDocument: { uri, version }, edits: textEdits(step.edits) };
    }
    const { overwrite, ignoreIfExists, recursive, ignoreIfNotExists } = step.options;
    const options = { overwrite, ignoreIfExists, recursive, ignoreIfNotExists };
    if (step.op === "rename") {
      return { kind: "rename", oldUri: String(step.uri), newUri: String(step.newUri), options };
    }
    return { kind: step.op, uri: String(step.uri), options };
  });
  return { documentChanges };
}

class Languages {
  /** `host` has the documents, and tells the editor. */
  constructor(host) {
    this.host = host;
    /** By kind: what was registered. */
    this.providers = new Map();
    this.collections = new Set();
    this.changedDiagnostics = new EventEmitter();
    /** Files whose problems the editor has yet to hear. */
    this.stale = new Set();
    this.actions = new Map();
    /** By file, then by id: the code lenses on show. */
    this.lenses = new Map();
    this.nextAction = 1;
  }

  // ------------------------------------------------------------------- registering

  add(kind, extension, selector, provider, more = {}) {
    const entry = { extension, selector, provider, ...more };
    if (!this.providers.has(kind)) this.providers.set(kind, []);
    this.providers.get(kind).push(entry);
    this.host.offersChanged();
    return new Disposable(() => {
      const all = this.providers.get(kind);
      if (all.includes(entry)) all.splice(all.indexOf(entry), 1);
      this.host.offersChanged();
    });
  }

  /** The providers of `kind` for a document, the best fitting first. */
  of(kind, document) {
    return (this.providers.get(kind) ?? [])
      .map((entry) => [match(entry.selector, document, this.host.root), entry])
      .filter(([fit]) => fit > 0)
      .sort((a, b) => b[0] - a[0])
      .map(([, entry]) => entry);
  }

  /** What the editor may ask about a document. */
  capabilities(document) {
    const of = (kind) => this.of(kind, document);
    const has = (kind) => of(kind).length > 0 || undefined;
    const characters = (kind, name) => [...new Set(of(kind).flatMap((entry) => entry[name] ?? []))];
    return {
      completionProvider: has("completion") && { triggerCharacters: characters("completion", "triggers") },
      hoverProvider: has("hover"),
      definitionProvider: has("definition"),
      typeDefinitionProvider: has("typeDefinition"),
      implementationProvider: has("implementation"),
      referencesProvider: has("references"),
      documentHighlightProvider: has("highlight"),
      documentSymbolProvider: has("symbols"),
      codeActionProvider: has("codeAction") && {
        resolveProvider: true,
        codeActionKinds: characters("codeAction", "kinds"),
      },
      executeCommandProvider: (has("codeAction") || has("lenses")) && { commands: [RUN] },
      // One that changes a part can change the whole.
      documentFormattingProvider: has("format") || has("formatRange"),
      documentRangeFormattingProvider: has("formatRange"),
      renameProvider: has("rename") && { prepareProvider: true },
      signatureHelpProvider: has("signature") && {
        triggerCharacters: characters("signature", "triggers"),
        retriggerCharacters: characters("signature", "retriggers"),
      },
      inlayHintProvider: has("hints"),
      codeLensProvider: has("lenses") && {},
    };
  }

  api(extension) {
    const simple = (kind) => (selector, provider) => this.add(kind, extension, selector, provider);
    return {
      match: (selector, document) => match(selector, document, this.host.root),
      getLanguages: async () => this.host.languageIds(),
      setLanguageConfiguration: () => new Disposable(() => {}),
      setTextDocumentLanguage: async () => {
        throw new Error("Knurl does not let extensions change a file's language");
      },
      registerCompletionItemProvider: (selector, provider, ...triggers) =>
        this.add("completion", extension, selector, provider, { triggers }),
      registerHoverProvider: simple("hover"),
      registerDefinitionProvider: simple("definition"),
      registerTypeDefinitionProvider: simple("typeDefinition"),
      registerImplementationProvider: simple("implementation"),
      registerReferenceProvider: simple("references"),
      registerDocumentHighlightProvider: simple("highlight"),
      registerDocumentSymbolProvider: simple("symbols"),
      registerWorkspaceSymbolProvider: (provider) => simple("allSymbols")("*", provider),
      registerCodeActionsProvider: (selector, provider, about) => {
        const kinds = list(about?.providedCodeActionKinds).map((kind) => kind.value);
        return this.add("codeAction", extension, selector, provider, { kinds });
      },
      registerDocumentFormattingEditProvider: simple("format"),
      registerDocumentRangeFormattingEditProvider: simple("formatRange"),
      registerRenameProvider: simple("rename"),
      registerSignatureHelpProvider: (selector, provider, first, ...rest) => {
        const about = typeof first === "object" ? first : { triggerCharacters: [first, ...rest] };
        return this.add("signature", extension, selector, provider, {
          triggers: list(about?.triggerCharacters).filter(Boolean),
          retriggers: list(about?.retriggerCharacters).filter(Boolean),
        });
      },
      registerInlayHintsProvider: (selector, provider) => {
        const added = simple("hints")(selector, provider);
        const changed = provider.onDidChangeInlayHints?.(() => this.host.refresh("inlayHint"));
        return Disposable.from(added, changed);
      },
      registerCodeLensProvider: (selector, provider) => {
        const added = simple("lenses")(selector, provider);
        const changed = provider.onDidChangeCodeLenses?.(() => this.host.refresh("codeLens"));
        return Disposable.from(added, changed);
      },
      createDiagnosticCollection: (name) => this.collection(name),
      getDiagnostics: (uri) => {
        if (uri) return this.problems(String(uri));
        const files = new Set([...this.collections].flatMap((c) => [...c.files.keys()]));
        return [...files].map((file) => [Uri.parse(file), this.problems(file)]);
      },
      onDidChangeDiagnostics: this.changedDiagnostics.event,
    };
  }

  // ---------------------------------------------------------------------- problems

  collection(name = "") {
    const files = new Map();
    const touch = (file) => {
      if (!this.stale.size) setImmediate(() => this.publish());
      this.stale.add(file);
    };
    const clear = () => {
      for (const file of files.keys()) touch(file);
      files.clear();
    };
    const set = (uri, problems) => {
      const file = String(uri);
      if (problems?.length) files.set(file, [...problems]);
      else files.delete(file);
      touch(file);
    };
    const own = {
      name,
      files,
      set: (first, problems) => {
        if (!Array.isArray(first)) return set(first, problems);
        const together = new Map();
        for (const [uri, more] of first) {
          const file = String(uri);
          together.set(file, more ? [...(together.get(file) ?? []), ...more] : []);
        }
        for (const [file, all] of together) set(file, all);
      },
      delete: (uri) => set(uri, undefined),
      clear,
      get: (uri) => files.get(String(uri)) ?? [],
      has: (uri) => files.has(String(uri)),
      forEach: (each, self) =>
        files.forEach((all, file) => each.call(self, Uri.parse(file), all, own)),
      dispose: () => {
        clear();
        this.collections.delete(own);
      },
      *[Symbol.iterator]() {
        for (const [file, all] of files) yield [Uri.parse(file), all];
      },
    };
    this.collections.add(own);
    return own;
  }

  problems(file) {
    return [...this.collections].flatMap((collection) => collection.files.get(file) ?? []);
  }

  /** Tells the editor, once for everything that changed in one go. */
  publish() {
    const files = [...this.stale];
    this.stale.clear();
    for (const file of files) {
      const about = { uri: file, version: this.host.opened(file)?.version };
      const problems = [...this.collections].flatMap((collection) =>
        (collection.files.get(file) ?? []).map((one) => ({
          ...diagnostic(one),
          source: one.source ?? (collection.name || undefined),
        })),
      );
      this.host.notify("textDocument/publishDiagnostics", { ...about, diagnostics: problems });
    }
    this.changedDiagnostics.fire({ uris: files.map((file) => Uri.parse(file)) });
  }

  // --------------------------------------------------------------------- answering

  /** Asks the providers of `kind`; one that fails is reported and left out. */
  async ask(kind, document, token, question, only) {
    const providers = this.of(kind, document).filter((entry) => !only || only(entry));
    const asked = providers.map(async (entry) => {
      try {
        return await question(entry.provider, entry);
      } catch (error) {
        if (!token.isCancellationRequested) this.host.failed(entry.extension, error);
        return undefined;
      }
    });
    return (await Promise.all(asked)).filter((answer) => answer !== undefined && answer !== null);
  }

  /** The answer of the first provider that has one. */
  async first(kind, document, token, question) {
    for (const { provider, extension } of this.chosen(kind, document)) {
      try {
        const answer = await question(provider);
        if (answer !== undefined && answer !== null) return answer;
      } catch (error) {
        this.host.failed(extension, error);
        throw error;
      }
    }
    return null;
  }

  /** The providers of `kind`; for formatting the one the settings name, if they do. */
  chosen(kind, document) {
    const all = this.of(kind, document);
    if (!kind.startsWith("format")) return all;
    const wanted = this.host.settings.get("editor.defaultFormatter", document.languageId);
    const own = all.filter((entry) => entry.extension.id === String(wanted).toLowerCase());
    return own.length ? own : all.slice(0, 1);
  }

  handlers() {
    /** With the document and the place of the question. */
    const about = (answer) => (params, token) => {
      const document = this.host.document(params.textDocument.uri);
      const position = params.position && Position.from(params.position);
      return answer({ params, token, document, position });
    };
    const places = (kind, method) =>
      about(async ({ params, token, document, position }) => {
        const found = await this.ask(kind, document, token, (provider) =>
          kind === "references"
            ? provider[method](document, position, params.context, token)
            : provider[method](document, position, token),
        );
        return found.flatMap(locations);
      });
    const formatted = (kind, method) =>
      about(async ({ params, token, document }) => {
        const options = params.options;
        const range = params.range && Range.from(params.range);
        const edits = await this.first(kind, document, token, (provider) =>
          range
            ? provider[method](document, range, options, token)
            : provider[method](document, options, token),
        );
        return textEdits(edits);
      });
    const whole = formatted("format", "provideDocumentFormattingEdits");
    const part = formatted("formatRange", "provideDocumentRangeFormattingEdits");

    return {
      "textDocument/completion": about(async ({ params, token, document, position }) => {
        const character = params.context?.triggerCharacter;
        const context = {
          triggerKind: (params.context?.triggerKind ?? 1) - 1,
          triggerCharacter: character,
        };
        const answers = await this.ask(
          "completion",
          document,
          token,
          (provider) => provider.provideCompletionItems(document, position, token, context),
          (entry) => character === undefined || entry.triggers.includes(character),
        );
        const lists = answers.map((a) => (Array.isArray(a) ? new CompletionList(a) : a));
        const items = lists.flatMap((l) => l.items ?? []);
        return {
          isIncomplete: items.length > MOST || lists.some((l) => l.isIncomplete),
          items: items.slice(0, MOST).map((item) => completion(item, document, position)),
        };
      }),
      "textDocument/hover": about(async ({ token, document, position }) => {
        const hovers = await this.ask("hover", document, token, (provider) =>
          provider.provideHover(document, position, token),
        );
        const texts = hovers.flatMap((hover) => list(hover.contents).map(markdown)).filter(Boolean);
        if (!texts.length) return null;
        const range = hovers.find((hover) => hover.range)?.range;
        return { contents: { kind: "markdown", value: texts.join("\n\n---\n\n") }, range };
      }),
      "textDocument/definition": places("definition", "provideDefinition"),
      "textDocument/typeDefinition": places("typeDefinition", "provideTypeDefinition"),
      "textDocument/implementation": places("implementation", "provideImplementation"),
      "textDocument/references": places("references", "provideReferences"),
      "textDocument/documentHighlight": about(async ({ token, document, position }) => {
        const found = await this.first("highlight", document, token, (provider) =>
          provider.provideDocumentHighlights(document, position, token),
        );
        return list(found).map(({ range, kind }) => ({ range, kind: (kind ?? 0) + 1 }));
      }),
      "textDocument/documentSymbol": about(async ({ token, document }) => {
        const found = await this.first("symbols", document, token, (provider) =>
          provider.provideDocumentSymbols(document, token),
        );
        return list(found).map((one) => symbol(one, document));
      }),
      "textDocument/formatting": about(async (question) => {
        const { document, params } = question;
        if (this.chosen("format", document).length) return whole(params, question.token);
        return part({ ...params, range: document.all() }, question.token);
      }),
      "textDocument/rangeFormatting": part,
      "textDocument/prepareRename": about(async ({ token, document, position }) => {
        const found = await this.first("rename", document, token, async (provider) => {
          if (provider.prepareRename) return provider.prepareRename(document, position, token);
          return document.getWordRangeAtPosition(position);
        });
        return found?.placeholder === undefined ? found : { ...found };
      }),
      "textDocument/rename": about(async ({ params, token, document, position }) => {
        const edit = await this.first("rename", document, token, (provider) =>
          provider.provideRenameEdits(document, position, params.newName, token),
        );
        return edit && workspaceEdit(edit, (uri) => this.host.opened(uri));
      }),
      "textDocument/signatureHelp": about(async ({ params, token, document, position }) => {
        const help = await this.first("signature", document, token, (provider) =>
          provider.provideSignatureHelp(document, position, token, params.context ?? {}),
        );
        const text = (one) => ({ ...one, documentation: plainText(one.documentation) });
        return (
          help && {
            ...help,
            signatures: list(help.signatures).map((one) => ({
              ...text(one),
              parameters: list(one.parameters).map(text),
            })),
          }
        );
      }),
      "textDocument/inlayHint": about(async ({ params, token, document }) => {
        const range = Range.from(params.range);
        const found = await this.ask("hints", document, token, (provider) =>
          provider.provideInlayHints(document, range, token),
        );
        return found.flat().map(({ position, label, kind, paddingLeft, paddingRight }) => ({
          position,
          label: typeof label === "string" ? label : list(label).map((part) => part.value).join(""),
          kind,
          paddingLeft,
          paddingRight,
        }));
      }),
      "textDocument/codeLens": about((question) => this.codeLenses(question)),
      "textDocument/codeAction": about((question) => this.codeActions(question)),
      "codeAction/resolve": async (action, token) => {
        const known = this.actions.get(action.data);
        const { given, provider, extension } = known ?? {};
        if (!given || given.edit || !provider.resolveCodeAction) return action;
        try {
          const resolved = (await provider.resolveCodeAction(given, token)) ?? given;
          known.given = resolved;
          return { ...action, ...this.codeAction(resolved, action.data) };
        } catch (error) {
          this.host.failed(extension, error);
          throw error;
        }
      },
      "workspace/symbol": async ({ query }, token) => {
        const answers = await Promise.all(
          (this.providers.get("allSymbols") ?? []).map(async ({ provider, extension }) => {
            try {
              return await provider.provideWorkspaceSymbols(query, token);
            } catch (error) {
              this.host.failed(extension, error);
              return [];
            }
          }),
        );
        return answers.flatMap(list).map((one) => symbol(one));
      },
    };
  }

  async codeActions({ params, token, document }) {
    const range = Range.from(params.range);
    const only = params.context.only?.[0];
    // The extension's own problems, with everything it said of them.
    const diagnostics = this.problems(String(document.uri)).filter((problem) =>
      Range.from(problem.range).intersection(range),
    );
    const { CodeActionKind } = require("./types.cjs");
    const context = {
      diagnostics,
      only: only === undefined ? undefined : new CodeActionKind(only),
      triggerKind: params.context.triggerKind ?? 1,
    };
    const answers = await this.ask("codeAction", document, token, async (provider, entry) => {
      const found = await provider.provideCodeActions(document, range, context, token);
      return list(found).map((given) => ({ given, provider, extension: entry.extension }));
    });
    return answers.flat().map((one) => {
      const id = this.nextAction++;
      this.actions.set(id, one);
      if (this.actions.size > ACTIONS) this.actions.delete(this.actions.keys().next().value);
      return this.codeAction(one.given, id);
    });
  }

  /** Filled in here: asking the editor to ask again would only take longer. */
  async codeLenses({ token, document }) {
    const answers = await this.ask("lenses", document, token, async (provider, entry) => {
      const found = list(await provider.provideCodeLenses(document, token)).slice(0, LENSES);
      const filled = found.map(async (lens) => {
        if (lens.command || !provider.resolveCodeLens) return lens;
        return (await provider.resolveCodeLens(lens, token)) ?? lens;
      });
      return (await Promise.all(filled)).map((given) => ({ ...entry, given }));
    });
    for (const file of this.lenses.keys()) {
      if (!this.host.opened(Uri.parse(file))) this.lenses.delete(file);
    }
    // Kept apart from the actions: a file can have more lenses than those are kept.
    const shown = new Map();
    this.lenses.set(String(document.uri), shown);
    return answers.flat().flatMap(({ given, extension }) => {
      const command = given.command;
      if (!command) return [];
      const id = `lens ${this.nextAction++}`;
      shown.set(id, { given: command, extension });
      return {
        range: given.range,
        command: {
          title: String(command.title).replace(/\$\([\w~-]+\)\s*/g, ""),
          command: command.command ? RUN : "",
          arguments: [id],
        },
      };
    });
  }

  codeAction(given, id) {
    // A provider may give a plain command instead of an action.
    const command = typeof given.command === "string" ? given : given.command;
    return {
      title: given.title,
      kind: given.kind?.value,
      isPreferred: given.isPreferred,
      disabled: given.disabled,
      diagnostics: given.diagnostics?.map(diagnostic),
      edit: given.edit && workspaceEdit(given.edit, (uri) => this.host.opened(uri)),
      command: command && { title: command.title ?? given.title, command: RUN, arguments: [id] },
      data: id,
    };
  }

  /** The command of the code action or lens that the user picked, and whose it is. */
  commandOf(id) {
    const shown = [this.actions, ...this.lenses.values()].find((known) => known.has(id));
    if (!shown) return undefined;
    const { given, extension } = shown.get(id);
    const command = typeof given.command === "string" ? given : given.command;
    return command && { extension, command: command.command, given: command.arguments ?? [] };
  }
}

module.exports = { Languages, RUN, match, workspaceEdit, textEdits };
