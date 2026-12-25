// Plays the editor for the tests of debuggers of extensions: starts the host, asks what
// the editor asks around a debug session, and prints what came back, a line for each.
// `node debug_driver.cjs <file with how to start it>`.
"use strict";
const fs = require("node:fs");
const path = require("node:path");
const { spawn } = require("node:child_process");

const { host, node, args, options } = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const { Connection } = require(path.join(host, "rpc.cjs"));

const child = spawn(node, args, { stdio: ["pipe", "pipe", "inherit"] });
const say = (name, what) => console.log(`${name}=${typeof what === "string" ? what : JSON.stringify(what)}`);
const ANSWERS = {
  "knurl/debugRequest": { result: "2" },
  "knurl/startDebugging": true,
  "knurl/message": 0,
};
const told = (method) => (params) => {
  say(method, params);
  return ANSWERS[method] ?? null;
};
const names = "message missing denied failed output debugMessage debugConsole debugRequest startDebugging stopDebugging changeBreakpoints"
  .split(" ")
  .map((name) => `knurl/${name}`);
const editor = new Connection(child.stdout, (bytes) => child.stdin.write(bytes), {
  ...Object.fromEntries(names.map((name) => [name, told(name)])),
});
const quiet = () => new Promise((resolve) => setTimeout(resolve, 150));

(async () => {
  await editor.request("initialize", { initializationOptions: options });
  editor.notify("initialized", {});
  const ask = async (method, params) => {
    const answer = await editor.request(method, params).catch((error) => `error ${error.message}`);
    say(method, answer);
    return answer;
  };
  await ask("knurl/debugProvide", { kind: "mock" });
  await ask("knurl/debugResolve", { stage: "before", kind: "mock", config: {} });
  await ask("knurl/debugResolve", { stage: "before", kind: "mock", config: { type: "mock", name: "cancel" } });
  await ask("knurl/debugResolve", { stage: "before", kind: "mock", config: { type: "mock", name: "open" } });
  await ask("knurl/debugResolve", { stage: "before", kind: "other", config: { type: "other", name: "theirs" } });
  await ask("knurl/debugResolve", { stage: "after", kind: "mock", config: { type: "mock", name: "done" } });
  await ask("knurl/debugResolve", { stage: "before", kind: "mock", config: "junk" });
  await ask("knurl/debugVariable", { kind: "mock", name: "AskForName", config: { name: "From file" } });
  await ask("knurl/debugVariable", { kind: "mock", name: "nobody.has.this" });
  const executable = { command: node, args: [path.join("x", "adapter.js")] };
  for (const how of ["inline", "server", "program", "pipe", "nothing", "given"]) {
    const configuration = { type: "mock", name: how, how };
    await ask("knurl/debugAdapter", { session: how, kind: "mock", configuration, executable });
  }
  await ask("knurl/debugAdapter", { session: "x", kind: "nobody", configuration: {} });
  // The inline adapter answers through the editor.
  editor.notify("knurl/debugSend", { session: "inline", message: { seq: 1, type: "request", command: "initialize" } });
  await quiet();
  editor.notify("knurl/debugStarted", { id: "inline", type: "mock", name: "S", configuration: { how: "inline" } });
  editor.notify("knurl/debugActive", { id: "inline" });
  editor.notify("knurl/debugEvent", { id: "inline", event: "mine", body: { x: 7 } });
  const file = path.join(options.root, "a.sample");
  editor.notify("knurl/debugBreakpoints", { breakpoints: [{ path: file, line: 2, enabled: true }, { path: 3 }] });
  editor.notify("knurl/debugBreakpoints", {
    breakpoints: [{ path: file, line: 2, condition: "y" }, { path: file, line: 9 }],
  });
  editor.notify("knurl/debugBreakpoints", { breakpoints: [{ path: file, line: 9 }] });
  await quiet();
  for (const command of ["debugs.request", "debugs.start", "debugs.breakpoints"]) {
    await ask("knurl/run", { command });
  }
  editor.notify("knurl/debugEnded", { id: "inline" });
  await quiet();
  await editor.request("shutdown");
  editor.notify("exit");
  child.on("exit", (code) => say("exit", code));
  setTimeout(() => (child.kill(), say("exit", "killed")), 5000).unref();
})().catch((error) => {
  say("driver", error.stack);
  child.kill();
});
