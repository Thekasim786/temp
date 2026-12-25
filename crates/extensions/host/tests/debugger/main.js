// An extension for the tests of debuggers: providers, an adapter factory, an inline
// adapter, and what extensions do with sessions.
"use strict";
const vscode = require("vscode");
const path = require("path");

/** An adapter that runs in the extension host: answers `initialize` and `threads`. */
class Inline {
  constructor() {
    this.said = new vscode.EventEmitter();
    this.onDidSendMessage = this.said.event;
    this.seq = 0;
  }
  handleMessage(message) {
    if (message.type !== "request") return;
    const body = message.command === "initialize" ? { supportsConfigurationDoneRequest: true } : {};
    this.said.fire({
      seq: ++this.seq,
      type: "response",
      request_seq: message.seq,
      success: true,
      command: message.command,
      body,
    });
  }
  dispose() {
    vscode.window.showInformationMessage("inline adapter gone");
  }
}

exports.activate = (context) => {
  const add = (one) => context.subscriptions.push(one);
  const say = (text) => vscode.window.showInformationMessage(text);
  add(
    vscode.debug.registerDebugConfigurationProvider("mock", {
      provideDebugConfigurations: () => [{ type: "mock", request: "launch", name: "Provided" }, "junk"],
      resolveDebugConfiguration(folder, config) {
        // F5 without launch.json: a configuration for the file in front.
        if (!config.type && !config.request && !config.name) {
          return { type: "mock", request: "launch", name: "From file", program: "${file}", who: "${command:AskForName}" };
        }
        if (config.name === "cancel") return undefined;
        if (config.name === "open") return null;
        return { ...config, folder: folder.name };
      },
      resolveDebugConfigurationWithSubstitutedVariables: (folder, config) => ({ ...config, after: true }),
    }),
    // Changes nothing: it does not count as having changed the configuration.
    vscode.debug.registerDebugConfigurationProvider("*", { resolveDebugConfiguration: (folder, config) => config }),
    vscode.debug.registerDebugConfigurationProvider("mock", { provideDebugConfigurations: () => [{ name: "dynamic" }] }, 2),
  );
  add(
    vscode.debug.registerDebugAdapterDescriptorFactory("mock", {
      createDebugAdapterDescriptor(session, executable) {
        const how = session.configuration.how;
        if (how === "inline") return new vscode.DebugAdapterInlineImplementation(new Inline());
        if (how === "server") return new vscode.DebugAdapterServer(4711, "localhost");
        if (how === "pipe") return new vscode.DebugAdapterNamedPipeServer("\\\\.\\pipe\\mock");
        if (how === "program") {
          return new vscode.DebugAdapterExecutable("node", ["adapter.js", 3], { cwd: "/x", env: { A: "1", B: 2 } });
        }
        if (how === "nothing") return undefined;
        say(`given ${path.basename(executable.command)} ${executable.args.map((a) => path.basename(a)).join(" ")}`);
        return executable;
      },
    }),
  );
  try {
    vscode.debug.registerDebugAdapterDescriptorFactory("mock", { createDebugAdapterDescriptor() {} });
  } catch (error) {
    say(`twice: ${error.message}`);
  }
  vscode.debug.registerDebugAdapterTrackerFactory("mock", { createDebugAdapterTracker() {} });

  add(
    vscode.debug.onDidStartDebugSession((s) => say(`started ${s.name} ${s.type} ${s.id} ${s.workspaceFolder?.name}`)),
    vscode.debug.onDidChangeActiveDebugSession((s) => say(`active ${s?.name ?? "none"}`)),
    vscode.debug.onDidReceiveDebugSessionCustomEvent((e) => say(`custom ${e.session.name} ${e.event} ${e.body.x}`)),
    vscode.debug.onDidTerminateDebugSession((s) => say(`ended ${s.name} ${vscode.debug.activeDebugSession?.name ?? "none"}`)),
    vscode.debug.onDidChangeBreakpoints(({ added, removed, changed }) => {
      const where = (b) => `${path.basename(b.location.uri.fsPath)}:${b.location.range.start.line}`;
      say(`breakpoints +${added.map(where)} -${removed.map(where)} ~${changed.map((b) => b.condition)} ${vscode.debug.breakpoints.length}`);
    }),
  );
  add(
    vscode.commands.registerCommand("debugs.name", (config) => `Ann of ${config.name}`),
    vscode.commands.registerCommand("debugs.request", async () => {
      vscode.debug.activeDebugConsole.appendLine("hello console");
      try {
        const answer = await vscode.debug.activeDebugSession.customRequest("evaluate", { expression: "1 + 1" });
        say(`evaluated ${answer.result}`);
      } catch (error) {
        say(`request: ${error.message}`);
      }
    }),
    vscode.commands.registerCommand("debugs.start", async () => {
      const started = await vscode.debug.startDebugging(undefined, { type: "mock", request: "launch", name: "Started" });
      const named = await vscode.debug.startDebugging(vscode.workspace.workspaceFolders[0], "From launch.json", {
        noDebug: true,
      });
      await vscode.debug.stopDebugging(vscode.debug.activeDebugSession);
      say(`start ${started} ${named}`);
    }),
    vscode.commands.registerCommand("debugs.breakpoints", async () => {
      const file = vscode.Uri.file(path.join(vscode.workspace.rootPath, "a.sample"));
      const at = new vscode.Location(file, new vscode.Position(4, 0));
      await vscode.debug.addBreakpoints([new vscode.SourceBreakpoint(at, true, "x > 1"), new vscode.FunctionBreakpoint("main")]);
      await vscode.debug.removeBreakpoints([new vscode.SourceBreakpoint(at)]);
    }),
  );
};
