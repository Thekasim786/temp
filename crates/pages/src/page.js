// Runs in a page before anything of its own: gives it `acquireVsCodeApi` and the theme.
// `config`: whether it has the network, whether its Undo and Redo are the editor's, the
// state it stored, as JSON, and its look.
(config) => {
  // Strict, so that a stack trace gives a page none of these functions, nor their text.
  "use strict";
  // Pages inside the page talk to it, not to the extension. Their window may have been touched
  // by the page before this runs (the first document of a frame reuses it), so nothing here
  // looks up anything a page could have put in place: `window` and `top` can't be.
  if (window !== window.top) {
    // The network is closed to it anyway; this is the second lock on the ways that don't go
    // through a proxy.
    if (!config.network) {
      // Each alone: in strict code one the page made to stay would stop the rest.
      try { delete window.RTCPeerConnection; } catch {}
      try { delete window.webkitRTCPeerConnection; } catch {}
      try { delete window.WebTransport; } catch {}
    }
    return;
  }
  if (!config.network) {
    delete window.RTCPeerConnection;
    delete window.webkitRTCPeerConnection;
    delete window.WebTransport;
  }
  if (!window.chrome?.webview) return;
  const { parse, stringify } = JSON;
  const bridge = window.chrome.webview;
  const send = bridge.postMessage.bind(bridge);
  // Taken now, before the page could put something in their place: `Function.prototype.call`
  // and `navigator` are the page's to change, `Reflect.apply` taken here is not.
  const { apply } = Reflect;
  const nav = navigator;
  const getter = (of, name) => Object.getOwnPropertyDescriptor(of.prototype, name).get;
  const [activation, active] = [getter(Navigator, "userActivation"), getter(UserActivation, "isActive")];
  const byUser = () => apply(active, apply(activation, nav, []), []) === true;
  // What the user did is believed only with this mark, which the page never sees: should the
  // bridge get out (through a getter the page replaced, while a message is handled), it
  // can say what it likes, but not that the user did something.
  const { mark } = config;

  // JSON has no bytes: they travel as text with a mark.
  const BYTES = "$knurl.bytes";
  function pack(key, value) {
    const own = this[key];
    const view = ArrayBuffer.isView(own);
    if (!view && !(own instanceof ArrayBuffer)) return value;
    const bytes = view ? new Uint8Array(own.buffer, own.byteOffset, own.byteLength) : new Uint8Array(own);
    let text = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    }
    return { [BYTES]: btoa(text), kind: view ? own.constructor.name : "ArrayBuffer" };
  }
  const KINDS = {
    ArrayBuffer: null, DataView, Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
    Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array,
  };
  const unpack = (key, value) => {
    if (typeof value?.[BYTES] !== "string") return value;
    // Stored before, so maybe broken: what can't be made into bytes stays as it is, instead
    // of breaking the page each time it is made again.
    try {
      const { buffer } = Uint8Array.from(atob(value[BYTES]), (c) => c.charCodeAt(0));
      const Kind = Object.hasOwn(KINDS, value.kind) ? KINDS[value.kind] : Uint8Array;
      return Kind ? new Kind(buffer) : buffer;
    } catch {
      return value;
    }
  };
  const text = (value) => stringify(value, pack) ?? "null";

  // ------------------------------------------------------------------------- the look

  const style = new CSSStyleSheet();
  document.adoptedStyleSheets = [style];
  let names = [];
  const dress = (look) => {
    // In a layer, whatever the page says itself wins.
    style.replaceSync(`@layer knurl { ${look.style} }`);
    const { style: own } = document.documentElement;
    for (const name of names) own.removeProperty(name);
    names = Object.keys(look.variables);
    for (const name of names) own.setProperty(name, look.variables[name]);
    const { body } = document;
    if (!body) return;
    body.classList.remove("vscode-light", "vscode-dark");
    body.classList.add(look.kind);
    body.dataset.vscodeThemeKind = look.kind;
    body.dataset.vscodeThemeName = look.name;
    body.dataset.vscodeThemeId = look.name;
  };
  const dressed = () => {
    if (document.documentElement) dress(config.look);
    return !!document.body;
  };
  if (!dressed()) {
    // As soon as there is something to dress, so that nothing flashes.
    const watch = new MutationObserver(() => dressed() && watch.disconnect());
    watch.observe(document, { childList: true, subtree: true });
  }

  // --------------------------------------------------------------------- the messages

  bridge.addEventListener("message", ({ data }) => {
    const what = data[0];
    if (what === "l") {
      config.look = parse(data.slice(1));
      dress(config.look);
    } else if (what === "m") {
      const { origin } = location;
      window.dispatchEvent(new MessageEvent("message", { data: parse(data.slice(1), unpack), origin }));
    }
  });
  Object.defineProperty(window.chrome, "webview", { value: undefined, writable: false, configurable: false });

  // In the editor of a file, Undo and Redo pressed outside its fields undo what was done to
  // the file, which the editor keeps. Only presses by the user count: the page can't make
  // them up.
  if (config.undo) {
    const fields = /^(INPUT|TEXTAREA|SELECT)$/;
    window.addEventListener(
      "keydown",
      (event) => {
        if (!event.isTrusted || event.altKey || !(event.ctrlKey || event.metaKey)) return;
        const key = event.key.toLowerCase();
        const redo = key === "y" || (key === "z" && event.shiftKey);
        if (key !== "z" && key !== "y") return;
        const at = event.composedPath()[0];
        if (at instanceof Element && (fields.test(at.tagName) || at.isContentEditable)) return;
        event.preventDefault();
        send(`r${mark}${redo ? 1 : 0}`);
      },
      true,
    );
  }

  let state = config.state === null ? undefined : parse(config.state, unpack);
  let acquired = false;
  const acquireVsCodeApi = () => {
    if (acquired) throw new Error("An instance of the VS Code API has already been acquired");
    acquired = true;
    return Object.freeze({
      postMessage: (message) => send((byUser() ? `u${mark}` : "m") + text(message)),
      setState: (value) => {
        state = value;
        send(`s${text(value)}`);
        return value;
      },
      getState: () => state,
    });
  };
  Object.defineProperty(window, "acquireVsCodeApi", { value: acquireVsCodeApi, writable: false });
}
