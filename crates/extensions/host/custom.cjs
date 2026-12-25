// Editors of their own that extensions bring for some files (`registerCustomEditorProvider`).
// The editor picks one by the file's name and keeps its tab; here the extension fills a web
// page for it. Of a text file the document is the editor's own: the extension changes it with
// edits, and saving it is the editor's. Of other files the document is the extension's: it
// says when it changed, and saves, reverts and undoes it when the editor asks. See ADR-041.
"use strict";

const path = require("node:path");
const { CancellationTokenSource, Disposable, Uri } = require("./types.cjs");

/** Kinds of editors, over all extensions of a host. */
const MOST_PROVIDERS = 200;
/** Editors of extensions open at once. */
const MOST_OPEN = 50;
/** Changes of one document that can be undone. */
const MOST_EDITS = 1000;
/** Longest an extension may take to open a file, and to save, revert or undo. */
const OPENING = 30_000;
const SAVING = 60_000;
/** Largest file the editor writes for an extension that saves its document. */
const MOST_SAVED = 64 * 1024 * 1024;

/** `file` as compared with others: the same file is the same whatever its spelling. */
function same(file) {
  const resolved = path.resolve(file);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function key(extension, viewType) {
  return `${extension.id}\n${viewType}`;
}

/** `work`, or a failure with `why` after `most` milliseconds. */
async function within(work, most, why) {
  let late;
  const slow = new Promise((_, reject) => {
    late = setTimeout(() => reject(new Error(why)), most);
  });
  try {
    return await Promise.race([work, slow]);
  } finally {
    clearTimeout(late);
  }
}

class CustomEditors {
  constructor(host) {
    this.host = host;
    /** Who makes editors, by extension and kind. */
    this.providers = new Map();
    /** The open ones, by the editor's number for their tab. */
    this.open = new Map();
  }

  /** Who makes editors of a kind, once the extensions that have them run. */
  async provider({ extension: id, viewType }) {
    const extension = this.host.extensions.get(id);
    if (!extension || typeof viewType !== "string") return undefined;
    await this.host.activate(`onCustomEditor:${viewType}`);
    return this.providers.get(key(extension, viewType));
  }

  /** Whether an editor of this kind shows text the editor keeps, or a document of its own. */
  async kind(asked) {
    const own = await this.provider(asked);
    if (!own) return { kind: null };
    return { kind: own.text ? "text" : "document" };
  }

  /** Opens the file at `path` in an editor of the extension, in the editor's tab `tab`. Of a
   * text file, the editor has opened the document first. */
  async openEditor(asked) {
    const { path: file, tab } = asked;
    if (typeof file !== "string" || !path.isAbsolute(file) || !Number.isSafeInteger(tab)) {
      throw new Error("there is no such file");
    }
    if (this.open.has(tab)) throw new Error("this tab has an editor already");
    if (this.open.size >= MOST_OPEN) throw new Error("too many editors of extensions are open");
    const own = await this.provider(asked);
    if (!own) throw new Error("the extension has no such editor");
    const { extension, viewType, provider, options } = own;
    const uri = Uri.file(file);
    const show = { preserveFocus: true };
    const panel = this.host.pages.panel(extension, viewType, path.basename(file), show, options, undefined, tab);
    const entry = { own, tab, panel, file, document: undefined, edits: [], at: 0, saved: 0, changed: false };
    entry.saving = false;
    entry.busy = Promise.resolve();
    this.open.set(tab, entry);
    panel.onDidDispose(() => this.closed(entry));
    const { token } = new CancellationTokenSource();
    try {
      await within(
        (async () => {
          if (own.text) {
            entry.document = await this.host.whenOpen(uri);
            await provider.resolveCustomTextEditor(entry.document, panel, token);
            return;
          }
          const context = { backupId: undefined, untitledDocumentData: undefined };
          const document = await provider.openCustomDocument(uri, context, token);
          if (!(document?.uri instanceof Uri)) throw new Error("it made no document of the file");
          entry.document = document;
          this.listen(own);
          await provider.resolveCustomEditor(document, panel, token);
        })(),
        OPENING,
        "it took too long to open the file",
      );
    } catch (error) {
      panel.dispose();
      this.host.failed(extension, error);
      throw error;
    }
    const editable = !own.text && typeof provider.onDidChangeCustomDocument === "function";
    return { opened: true, editable };
  }

  /** Hears of the changes of its documents, once for each kind. */
  listen(own) {
    const { provider } = own;
    if (own.listening || typeof provider.onDidChangeCustomDocument !== "function") return;
    own.listening = provider.onDidChangeCustomDocument((change) => this.changed(own, change));
  }

  changed(own, change) {
    const entry = [...this.open.values()].find((one) => one.own === own && one.document === change?.document);
    if (!entry) return;
    if (typeof change.undo === "function" && typeof change.redo === "function") {
      // What was undone is gone, and the saved state with it if it was there.
      entry.edits.length = entry.at;
      if (entry.saved > entry.at) entry.saved = -1;
      entry.edits.push(change);
      entry.at += 1;
      if (entry.edits.length > MOST_EDITS) {
        entry.edits.shift();
        entry.at -= 1;
        entry.saved -= 1;
      }
    } else {
      // A change that can't be undone: unsaved until saved or reverted.
      entry.changed = true;
    }
    this.tell(entry);
  }

  dirty(entry) {
    return entry.changed || entry.at !== entry.saved;
  }

  tell(entry) {
    const dirty = this.dirty(entry);
    if (entry.told === dirty) return;
    entry.told = dirty;
    this.host.notify("knurl/customDirty", { tab: entry.tab, dirty });
  }

  /** What the user does with a document of the extension: save, revert, undo or redo it.
   * One thing at a time; the answer says whether it was done. */
  do({ tab, what }) {
    const entry = this.open.get(tab);
    if (!entry || entry.own.text) return Promise.reject(new Error("there is no such editor"));
    const done = entry.busy.then(() => this.doNow(entry, what));
    entry.busy = done.catch(() => {});
    return done;
  }

  async doNow(entry, what) {
    const { provider, extension } = entry.own;
    const { token } = new CancellationTokenSource();
    const call = async (work, why) => {
      try {
        await within(Promise.resolve(work()), SAVING, why);
      } catch (error) {
        this.host.failed(extension, error);
        throw error;
      }
    };
    switch (what) {
      case "undo": {
        if (entry.at === 0) return { done: false };
        const edit = entry.edits[entry.at - 1];
        await call(() => edit.undo(), "it took too long to undo");
        entry.at -= 1;
        break;
      }
      case "redo": {
        if (entry.at >= entry.edits.length) return { done: false };
        const edit = entry.edits[entry.at];
        await call(() => edit.redo(), "it took too long to redo");
        entry.at += 1;
        break;
      }
      case "save":
        if (typeof provider.saveCustomDocument !== "function") throw new Error("it can't save the file");
        entry.saving = true;
        try {
          await call(() => provider.saveCustomDocument(entry.document, token), "it took too long to save");
        } finally {
          entry.saving = false;
        }
        entry.saved = entry.at;
        entry.changed = false;
        break;
      case "revert":
        if (typeof provider.revertCustomDocument !== "function") throw new Error("it can't revert the file");
        await call(() => provider.revertCustomDocument(entry.document, token), "it took too long to revert");
        entry.saved = entry.at;
        entry.changed = false;
        break;
      default:
        throw new Error("Knurl does not know what to do");
    }
    this.tell(entry);
    return { done: true };
  }

  /** The editor saving `file` for `extension` right now, at the user's word: while it does,
   * the extension may write that one file even without full access. */
  saving(extension, file) {
    const wanted = same(file);
    for (const entry of this.open.values()) {
      if (entry.saving && entry.own.extension === extension && same(entry.file) === wanted) return entry;
    }
    return undefined;
  }

  /** Has the editor write `bytes` to the file of `entry`, which it is saving. */
  async write(entry, bytes) {
    if (!(bytes instanceof Uint8Array)) throw new TypeError("the content must be bytes (a Uint8Array)");
    if (bytes.byteLength > MOST_SAVED) throw new Error("the file is too large to save this way");
    const data = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64");
    await this.host.request("knurl/saveCustom", { tab: entry.tab, data });
  }

  /** The tab is closed: the document of the extension is done with. */
  closed(entry) {
    if (this.open.get(entry.tab) !== entry) return;
    this.open.delete(entry.tab);
    if (!entry.own.text) {
      try {
        entry.document?.dispose?.();
      } catch (error) {
        this.host.failed(entry.own.extension, error);
      }
    }
  }

  /** The function of `window` for them. */
  api(extension) {
    return {
      registerCustomEditorProvider: (viewType, provider, options) => {
        viewType = String(viewType);
        const named = [extension.manifest.contributes?.customEditors ?? []].flat();
        // Only the kinds it names: the editor knows of no others.
        if (!named.some((one) => one?.viewType === viewType)) {
          this.host.output("Extensions", [`${extension.name} has an editor it does not name: ${viewType}`]);
          return new Disposable(() => {});
        }
        const text = typeof provider?.resolveCustomTextEditor === "function";
        const document =
          typeof provider?.openCustomDocument === "function" && typeof provider?.resolveCustomEditor === "function";
        if (!text && !document) throw new Error("an editor needs resolveCustomTextEditor or resolveCustomEditor");
        const id = key(extension, viewType);
        if (this.providers.has(id)) throw new Error(`an editor for ${viewType} is already registered`);
        if (this.providers.size >= MOST_PROVIDERS) throw new Error("too many editors");
        const own = { extension, viewType, provider, text, options: options?.webviewOptions ?? {} };
        this.providers.set(id, own);
        return new Disposable(() => {
          if (this.providers.get(id) !== own) return;
          this.providers.delete(id);
          own.listening?.dispose?.();
        });
      },
    };
  }
}

module.exports = { CustomEditors };
