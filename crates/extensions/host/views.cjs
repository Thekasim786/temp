// Views in the side bar: trees whose branches the editor asks for as the user opens them.
// Nothing is worked out for a view that is closed.
"use strict";

const { createHash } = require("node:crypto");
const path = require("node:path");
const { Disposable, EventEmitter } = require("./types.cjs");

/** Most items of one branch; what comes after them is counted. */
const BRANCHES = 2000;

const text = (value) => (value === undefined || value === null ? undefined : String(value));
/** Made from the names on the way to an item, so a branch stays open when the tree is made
    anew. Short, however long the names are. */
const keyFor = (...way) => createHash("sha256").update(way.join("\n")).digest("base64url").slice(0, 22);
const words = (value) => text(typeof value === "object" && value ? (value.value ?? value.label) : value);

class View {
  constructor(host, extension, id) {
    Object.assign(this, { host, extension, id });
    this.provider = undefined;
    this.watching = undefined;
    /** What makes its page, if it has one in place of a tree: `{ provider, make }`. */
    this.web = undefined;
    /** By key: what the editor was told of, with the keys below it. */
    this.known = new Map();
    this.about = {};
    this.selection = [];
    this.visible = false;
    this.events = Object.fromEntries(
      ["opened", "closed", "selected", "shown"].map((name) => [name, new EventEmitter()]),
    );
  }

  give(provider) {
    this.watching?.dispose();
    this.provider = provider;
    this.known.clear();
    this.watching = provider?.onDidChangeTreeData?.((changed) => this.changed(changed));
    this.host.viewsChanged();
    this.host.notify("knurl/viewChanged", { view: this.id });
  }

  giveWeb(web) {
    this.web?.page?.then((page) => page.close()).catch(() => {});
    this.web = web;
    this.host.notify("knurl/viewChanged", { view: this.id });
  }

  /** Its page, made once: again only if that failed or it was closed. None if it was
      closed while it was made. */
  async page() {
    const { web } = this;
    if (web.made?.closed) web.page = web.made = undefined;
    web.page ??= web.make();
    try {
      web.made = await web.page;
      return web.made.closed ? undefined : web.made;
    } catch (error) {
      web.page = undefined;
      this.host.failed(this.extension, error);
      throw error;
    }
  }

  changed(changed) {
    const elements = changed === undefined || changed === null ? [undefined] : [changed].flat();
    for (const element of elements) {
      const key = element === undefined ? "" : this.keyOf(element);
      // One the editor never saw is not on the screen either.
      if (key !== undefined) this.host.notify("knurl/viewChanged", { view: this.id, item: key });
    }
  }

  keyOf(element) {
    for (const [key, one] of this.known) if (one.element === element) return key;
    return undefined;
  }

  async children(key) {
    if (this.web) {
      const page = await this.page();
      return page ? { items: [], page: page.id } : { items: [], waiting: true };
    }
    if (!this.provider) return { items: [], waiting: true };
    const parent = key ? this.known.get(key) : undefined;
    if (key && !parent) return { items: [] };
    const { provider } = this;
    const elements = [(await provider.getChildren(parent?.element)) ?? []].flat();
    const some = elements.slice(0, BRANCHES);
    const items = await Promise.all(some.map((element) => provider.getTreeItem(element)));
    // Another tree took its place meanwhile, and has said so.
    if (provider !== this.provider) return { items: [], waiting: true };
    this.forget(key);
    const names = new Map();
    const told = items.map((item, i) => {
      const uri = item.resourceUri;
      const label = words(item.label) ?? (uri ? path.basename(uri.path) : "");
      const name = item.id ?? label;
      const same = names.get(name) ?? 0;
      names.set(name, same + 1);
      const own = keyFor(key, name, same);
      this.known.set(own, { element: some[i], item, below: [] });
      return this.told(own, label, item, uri);
    });
    const below = told.map((one) => one.key);
    if (parent) parent.below = below;
    else this.top = below;
    return { items: told, more: elements.length - some.length };
  }

  /** What was under `key` is not there any more. */
  forget(key) {
    const left = [...((key ? this.known.get(key)?.below : this.top) ?? [])];
    while (left.length) {
      const known = left.pop();
      left.push(...(this.known.get(known)?.below ?? []));
      this.known.delete(known);
    }
  }

  told(key, label, item, uri) {
    const icon = item.iconPath?.id;
    let description = item.description;
    if (description === true) description = uri ? path.dirname(uri.fsPath) : undefined;
    return {
      key,
      label,
      description: text(description === false ? undefined : description),
      tooltip: words(item.tooltip),
      open: item.collapsibleState ?? 0,
      click: !!item.command,
      context: text(item.contextValue),
      icon: text(icon),
      file: uri && (icon === "file" || !item.iconPath) ? path.basename(uri.path) : undefined,
      folder: icon === "folder" || undefined,
    };
  }

  /** What the user did. */
  async did(what, key) {
    if (what === "show" || what === "hide") {
      const visible = what === "show";
      if (visible === this.visible) return;
      this.visible = visible;
      this.events.shown.fire({ visible });
      return;
    }
    const known = this.known.get(key);
    if (!known) return;
    const { element, item } = known;
    if (what === "open") return this.events.opened.fire({ element });
    if (what === "close") return this.events.closed.fire({ element });
    this.selection = [element];
    this.events.selected.fire({ selection: this.selection });
    const command = item.command ?? (await this.provider.resolveTreeItem?.(item, element))?.command;
    if (command?.command) {
      await this.extension.api.commands.executeCommand(command.command, ...(command.arguments ?? []));
    }
  }

  /** What an extension holds of it. */
  handle() {
    const view = this;
    const { opened, closed, selected, shown } = this.events;
    const handle = {
      get selection() {
        return view.selection;
      },
      get visible() {
        return view.visible;
      },
      onDidExpandElement: opened.event,
      onDidCollapseElement: closed.event,
      onDidChangeSelection: selected.event,
      onDidChangeVisibility: shown.event,
      onDidChangeCheckboxState: () => new Disposable(() => {}),
      reveal: async () => {},
      dispose: () => view.give(undefined),
    };
    for (const name of ["title", "description", "message", "badge"]) {
      Object.defineProperty(handle, name, {
        get: () => view.about[name],
        set: (value) => {
          view.about[name] = value;
          view.host.viewsChanged();
        },
      });
    }
    return handle;
  }

  state() {
    const { title, description, message, badge } = this.about;
    return {
      view: this.id,
      title: text(title),
      description: text(description),
      message: words(message),
      badge: Number.isFinite(badge?.value) ? badge.value : undefined,
    };
  }
}

class Views {
  constructor(host) {
    this.host = host;
    this.views = new Map();
  }

  has(extension, id) {
    const own = Object.values(extension.manifest.contributes?.views ?? {}).flat();
    return own.some((one) => one?.id === String(id));
  }

  view(extension, id) {
    const name = String(id);
    let view = this.views.get(name);
    if (!this.has(extension, name)) throw new Error(`there is no view '${name}'`);
    if (!view) this.views.set(name, (view = new View(this.host, extension, name)));
    return view;
  }

  /** The view that command `id` would show, if it is one that does. */
  named(id) {
    const [, place] = /^workbench\.view\.extension\.(.+)$/.exec(id) ?? [];
    const name = id.replace(/\.focus$/, "");
    for (const { manifest } of this.host.extensions.values()) {
      const views = manifest.contributes?.views ?? {};
      if (place) {
        const [first] = [views[place] ?? []].flat();
        if (first) return first.id;
      } else if (name !== id && Object.values(views).flat().some((view) => view.id === name)) {
        return name;
      }
    }
    return undefined;
  }

  /** The functions of `window` for them. */
  api(extension) {
    return {
      createTreeView: (id, options) => {
        const view = this.view(extension, id);
        view.give(options.treeDataProvider);
        return view.handle();
      },
      registerTreeDataProvider: (id, provider) => {
        const view = this.view(extension, id);
        view.give(provider);
        return new Disposable(() => view.provider === provider && view.give(undefined));
      },
    };
  }

  states() {
    return [...this.views.values()].map((view) => view.state());
  }

  async children(id, key) {
    const event = `onView:${id}`;
    await this.host.activate(event);
    const view = this.views.get(id);
    if (view) return view.children(key ?? "");
    const owner = [...this.host.extensions.values()].find(({ events }) => events.has(event));
    if (owner?.problem) throw new Error(`the extension could not start: ${owner.problem}`);
    return { items: [], waiting: true };
  }

  async did(id, what, key) {
    await this.views.get(id)?.did(what, key);
  }

  /** The element behind an item, for a command of its menu. */
  element(id, key) {
    return this.views.get(id)?.known.get(key)?.element;
  }
}

module.exports = { Views };
