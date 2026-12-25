// Plays the editor for the tests: starts the host, asks it things, and prints what came
// back, a line for each. `node driver.cjs <file with how to start it>`.
"use strict";
const fs = require("node:fs");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { pathToFileURL } = require("node:url");

const { host, node, args, options } = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const { Connection } = require(path.join(host, "rpc.cjs"));

const child = spawn(node, args, {
  stdio: ["pipe", "pipe", "inherit"],
  env: { ...process.env, SAMPLE_SECRET: "secret" },
});
const say = (name, what) => console.log(`${name}=${typeof what === "string" ? what : JSON.stringify(what)}`);
const ANSWERS = {
  "knurl/input": "Ann",
  "knurl/pick": 1,
  "knurl/message": 0,
  "knurl/chooseFiles": [path.join(options.root, "chosen")],
  "knurl/terminal": { id: 4, pid: 77 },
};
/** Pages that are editors of files: by the number of their tab, the page. */
const editors = new Map();
/** Tasks run by their extension: by the number of their terminal, the run. */
const custom = new Map();
const runCustom = (execution, key, terminal) => {
  custom.set(terminal, execution);
  editor.notify("knurl/taskStarted", { execution, key });
  editor
    .request("knurl/runCustomTask", { execution, key, terminal, cols: 80, rows: 24 })
    .then((answer) => say("knurl/runCustomTask", answer), (error) => say("knurl/runCustomTask", error.message));
};
const told = (method) => (params) => {
  // Long output is told by its size, its start and its end.
  if (method === "knurl/terminalWrite") {
    const { id, data } = params;
    say(method, { id, size: data.length, start: data.slice(0, 12), end: data.slice(-4) });
    // What the user does in it, once it shows something.
    if (id === 5 && data.startsWith("hello")) {
      setTimeout(() => {
        editor.notify("knurl/terminalResized", { id, cols: 100, rows: 30 });
        editor.notify("knurl/terminalInput", { id, data: "q" });
      }, 50);
    }
    return true;
  }
  say(method, params);
  if (method === "knurl/page" && params.do === "open" && params.custom) editors.set(params.custom, params.page);
  if (method === "knurl/pick" && params.many) return [0, 2];
  if (method === "knurl/terminal" && params.pty) return { id: 5, cols: 80, rows: 24 };
  if (method === "knurl/terminalClose") editor.notify("knurl/terminalClosed", { id: params.id, code: 3 });
  if (method === "knurl/terminalEnd") {
    const execution = custom.get(params.id);
    if (execution) editor.notify("knurl/taskEnded", { execution, code: params.code });
    editor.notify("knurl/terminalClosed", params);
  }
  // A task runs, and ends when it is stopped; one its extension runs itself runs there.
  if (method === "knurl/executeTask") {
    if (params.task.kind === "custom") setTimeout(() => runCustom(params.execution, null, 10), 20);
    else setTimeout(() => editor.notify("knurl/taskStarted", { execution: params.execution, pid: 55 }), 20);
    return true;
  }
  if (method === "knurl/terminateTask") {
    setTimeout(() => editor.notify("knurl/taskEnded", { execution: params.execution, code: 9 }), 60);
  }
  return method === "workspace/applyEdit" ? { applied: true } : (ANSWERS[method] ?? null);
};
const names = ["workspace/applyEdit", "textDocument/publishDiagnostics"];
for (const name of [
  "status output missing denied failed decorations message pick input secret context views viewChanged",
  "showView page chooseFiles terminal terminalText terminalShow terminalClose executeTask terminateTask",
  "pageSerializer customDirty saveCustom",
  "terminalWrite terminalEnd terminalName terminalSize",
].flatMap((some) => some.split(" "))) {
  names.push(`knurl/${name}`);
}
const editor = new Connection(child.stdout, (bytes) => child.stdin.write(bytes), {
  ...Object.fromEntries(names.map((name) => [name, told(name)])),
  "knurl/offers": ({ documents }) => {
    say("offers", documents.map((one) => Object.keys(one.capabilities).sort().join(" ")));
  },
});
const quiet = () => new Promise((resolve) => setTimeout(resolve, 150));
// A test that waits for ever helps nobody: what was heard so far is printed.
setTimeout(() => {
  say("driver", "gave up after 60 s");
  child.kill();
  process.exit(1);
}, 60_000).unref();

(async () => {
  const { capabilities } = await editor.request("initialize", { initializationOptions: options });
  say("encoding", capabilities.positionEncoding);
  editor.notify("initialized", {});
  const uri = String(pathToFileURL(path.join(options.root, "a.sample")));
  const textDocument = { uri, languageId: "sample", version: 1, text: "one\nbad thing\n" };
  editor.notify("textDocument/didOpen", { textDocument });
  const about = { uri, selections: [[0, 0, 0, 3]], visible: [0, 1], tabSize: 2, insertSpaces: true };
  editor.notify("knurl/editor", { active: about, visible: [uri] });
  await editor.request("knurl/activate", { events: ["onStartupFinished"] });
  await quiet();
  const at = { textDocument: { uri }, position: { line: 1, character: 1 } };
  const ask = async (method, more) => {
    const answer = await editor.request(method, { ...at, ...more }).catch((error) => error.message);
    say(method, answer);
    return answer;
  };
  await ask("textDocument/completion", { context: { triggerKind: 1 } });
  await ask("textDocument/hover");
  await ask("textDocument/formatting", { options: { tabSize: 2, insertSpaces: true } });
  const range = { start: at.position, end: at.position };
  await ask("textDocument/codeAction", { range, context: { diagnostics: [] } });
  const [lens] = await ask("textDocument/codeLens");
  await ask("workspace/executeCommand", lens.command);
  await ask("workspace/executeCommand", { ...lens.command, arguments: ["lens 0"] });
  const change = { range: { start: { line: 1, character: 0 }, end: { line: 1, character: 3 } }, text: "fine" };
  editor.notify("textDocument/didChange", { textDocument: { uri, version: 2 }, contentChanges: [change] });
  editor.notify("workspace/didChangeConfiguration", { settings: { "sample.word": "changed" } });
  await quiet();
  await ask("textDocument/completion", { context: { triggerKind: 1 } });
  const view = "sample.view";
  const [root] = (await ask("knurl/viewItems", { view })).items;
  const [, leaf] = (await ask("knurl/viewItems", { view, item: root.key })).items;
  await ask("knurl/viewDid", { view, what: "select", item: leaf.key });
  await quiet();
  await ask("knurl/viewItems", { view, item: root.key });
  await ask("knurl/run", { command: "sample.leaf", view, item: leaf.key });
  await ask("knurl/run", { command: "sample.leaf", view, item: root.key });
  await ask("knurl/viewItems", { view: "sample.other" });
  await ask("knurl/viewItems", { view: "later.view" });
  await ask("knurl/viewItems", { view: "broken.view" });
  const { page } = await ask("knurl/viewItems", { view: "sample.page" });
  const bytes = { "$knurl.bytes": "AQL/", kind: "Uint8Array" };
  await ask("knurl/pageSaid", { page, json: JSON.stringify({ bytes }) });
  await ask("knurl/viewDid", { view: "sample.page", what: "show" });
  await ask("knurl/viewDid", { view: "sample.page", what: "hide" });
  await ask("knurl/viewItems", { view: "sample.page" });
  await ask("knurl/run", { command: "sample.tab" });
  editor.notify("knurl/pageDid", { page: page + 1, what: "seen", visible: true, active: false });
  editor.notify("knurl/pageDid", { page: page + 1, what: "closed" });
  await ask("knurl/pageSaid", { page: page + 1, json: "1" });
  const old = { extension: "test.sample", viewType: "tab", title: "Old", revive: 7 };
  await ask("knurl/revivePage", { ...old, state: JSON.stringify({ n: 1 }) });
  await ask("knurl/revivePage", { ...old, viewType: "unknown" });
  await ask("knurl/revivePage", { ...old, state: "{not json" });
  // Editors of its own, of the text open in the editor and of a document of its own.
  const doc = path.join(options.root, "x.sdoc");
  const editorOf = (viewType, more) => ({ extension: "test.sample", viewType, ...more });
  for (const kind of ["sample.text", "sample.doc", "sample.unnamed", "sample.none"]) {
    await ask("knurl/customEditor", editorOf(kind));
  }
  await ask("knurl/openCustomEditor", editorOf("sample.text", { path: path.join(options.root, "a.sample"), tab: 21 }));
  await ask("knurl/openCustomEditor", editorOf("sample.doc", { path: doc, tab: 22 }));
  await ask("knurl/openCustomEditor", editorOf("sample.doc", { path: doc, tab: 22 }));
  await ask("knurl/openCustomEditor", editorOf("sample.doc", { path: "x.sdoc", tab: 23 }));
  for (const what of ["undo", "undo", "redo", "save", "revert", "fly"]) {
    await ask("knurl/customDo", { tab: 22, what });
  }
  await ask("knurl/customDo", { tab: 21, what: "save" });
  // The user closes it: its document is done with.
  editor.notify("knurl/pageDid", { page: editors.get(22), what: "closed" });
  await quiet();
  await ask("knurl/customDo", { tab: 22, what: "save" });
  await ask("knurl/run", { command: "sample.choose", uri });
  await ask("knurl/run", { command: "sample.terminal" });
  await ask("knurl/run", { command: "sample.pty" });
  // From a `command:` link: its arguments come as they were written.
  await ask("knurl/run", { command: "sample.say", args: ["link", 3] });
  // Its tasks: those it makes, and those it completes for entries of tasks.json.
  const wanted = [
    { type: "sample", word: "resolved", label: "mine" },
    { type: "sample", word: "hello", label: "customized" },
    { type: "other" },
  ];
  const { provided } = await ask("knurl/tasks", { wanted });
  editor.notify("knurl/taskStarted", { execution: "r1", key: provided[0].key, pid: 8 });
  editor.notify("knurl/taskEnded", { execution: "r1", code: 0 });
  editor.notify("knurl/taskStarted", { execution: "r2", key: "unknown", pid: 9 });
  // The user runs the one it runs itself.
  runCustom("r3", provided.find((one) => one.kind === "custom").key, 9);
  await quiet();
  await ask("knurl/run", { command: "sample.task" });
  await quiet();
  for (const command of ["sample.upper", "sample.ask", "sample.reach", "sample.none"]) {
    await ask("knurl/run", { command });
  }
  await quiet();
  await editor.request("shutdown");
  editor.notify("exit");
  child.on("exit", (code) => say("exit", code));
  setTimeout(() => (child.kill(), say("exit", "killed")), 5000).unref();
})().catch((error) => {
  say("driver", error.stack);
  child.kill();
});
