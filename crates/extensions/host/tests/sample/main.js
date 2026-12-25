// An extension for the tests: some of everything the host offers.
"use strict";
const vscode = require("vscode");
const fs = require("fs");
const os = require("os");
const path = require("path");
const { helper } = require("./helper");

exports.activate = async (context) => {
  const languages = [{ language: "sample", scheme: "file" }];
  const word = () => vscode.workspace.getConfiguration("sample").get("word");
  const add = (one) => context.subscriptions.push(one);

  add(
    vscode.languages.registerCompletionItemProvider(
      languages,
      {
        provideCompletionItems(document, position) {
          const item = new vscode.CompletionItem("greet", vscode.CompletionItemKind.Function);
          item.insertText = new vscode.SnippetString("greet(${1:name})");
          item.detail = document.lineAt(position).text;
          return [item, new vscode.CompletionItem(word())];
        },
      },
      ".",
    ),
  );
  add(
    vscode.languages.registerHoverProvider("sample", {
      provideHover: (document, position) =>
        new vscode.Hover(`**${document.getText(document.getWordRangeAtPosition(position))}**`),
    }),
  );
  add(
    vscode.languages.registerDocumentRangeFormattingEditProvider("sample", {
      provideDocumentRangeFormattingEdits: (document, range, options) => [
        vscode.TextEdit.replace(range, `${" ".repeat(options.tabSize)}${document.getText(range).trim()}\n`),
      ],
    }),
  );
  const problems = vscode.languages.createDiagnosticCollection("sample");
  const check = (document) => {
    const found = [...document.getText().matchAll(/bad/g)].map(
      ({ index }) =>
        new vscode.Diagnostic(
          new vscode.Range(document.positionAt(index), document.positionAt(index + 3)),
          "This is bad",
          vscode.DiagnosticSeverity.Warning,
        ),
    );
    problems.set(document.uri, found);
  };
  vscode.workspace.textDocuments.forEach(check);
  add(vscode.workspace.onDidChangeTextDocument(({ document }) => check(document)));
  add(
    vscode.languages.registerCodeActionsProvider("sample", {
      provideCodeActions: (document, range, { diagnostics }) =>
        diagnostics.map((problem) => {
          const fix = new vscode.CodeAction("Make it good", vscode.CodeActionKind.QuickFix);
          fix.edit = new vscode.WorkspaceEdit();
          fix.edit.replace(document.uri, problem.range, "good");
          return fix;
        }),
    }),
  );
  add(
    vscode.languages.registerCodeLensProvider("sample", {
      provideCodeLenses: () => [
        new vscode.CodeLens(new vscode.Range(0, 0, 0, 3)),
        new vscode.CodeLens(new vscode.Range(1, 0, 1, 3), { title: "Only words", command: "" }),
      ],
      resolveCodeLens: (lens) => {
        lens.command = { title: "$(play) Say it", command: "sample.say", arguments: ["lens", 7] };
        return lens;
      },
    }),
  );
  add(
    vscode.commands.registerCommand("sample.say", (...given) => {
      vscode.window.showInformationMessage(`said ${given.join(" ")}`);
    }),
  );

  add(
    vscode.commands.registerTextEditorCommand("sample.upper", (editor, edit) => {
      for (const selection of editor.selections) {
        edit.replace(selection, editor.document.getText(selection).toUpperCase());
      }
      const look = vscode.window.createTextEditorDecorationType({ backgroundColor: "#ff000040" });
      editor.setDecorations(look, [new vscode.Range(0, 0, 0, 3)]);
    }),
  );
  add(
    vscode.commands.registerCommand("sample.ask", async (...given) => {
      if (given.length) throw new Error("the palette gives no arguments");
      const name = await vscode.window.showInputBox({ prompt: "Name?" });
      const size = await vscode.window.showQuickPick(["small", "large"]);
      const answer = await vscode.window.showWarningMessage(`${name}, ${size}?`, "Yes", "No");
      await context.globalState.update("answer", answer);
      await context.secrets.store("key", "value");
      vscode.window.showInformationMessage(`${context.globalState.get("answer")} ${helper}`);
    }),
  );
  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 5);
  status.text = "$(check) Sample";
  status.command = "sample.ask";
  status.show();

  // A view in the side bar, whose items change when one is chosen.
  let leaves = ["one", "one"];
  const changed = new vscode.EventEmitter();
  const tree = vscode.window.createTreeView("sample.view", {
    treeDataProvider: {
      onDidChangeTreeData: changed.event,
      getChildren: (element) => (element ? leaves.map((name) => ({ name })) : [{ name: "root", below: true }]),
      getTreeItem: ({ name, below }) => {
        const item = new vscode.TreeItem(name, below ? 2 : 0);
        if (below) return item;
        item.contextValue = "leaf";
        item.description = name.length;
        item.command = { command: "sample.leaf", arguments: [name] };
        return item;
      },
    },
  });
  add(
    vscode.commands.registerCommand("sample.leaf", (chosen) => {
      tree.message = `chosen: ${chosen.name ?? chosen}, selected: ${tree.selection.length}`;
      leaves = ["two"];
      changed.fire();
    }),
  );
  vscode.commands.executeCommand("setContext", "sample.kinds", { a: 1, b: 2 });
  add(
    vscode.commands.registerCommand("sample.choose", async (uri, uris) => {
      const items = ["red", "green", "blue"].map((label) => ({ label, picked: label === "red" }));
      const many = await vscode.window.showQuickPick(items, { canPickMany: true });
      const [file] = await vscode.window.showOpenDialog({ canSelectFolders: true });
      const chosen = [...many.map((one) => one.label), path.basename(file.fsPath), uris.length];
      vscode.window.showInformationMessage(`chose ${chosen.join(" ")} for ${path.basename(uri.fsPath)}`);
      await vscode.commands.executeCommand("sample.view.focus");
    }),
  );
  add(
    vscode.commands.registerCommand("sample.terminal", async () => {
      const terminal = vscode.window.createTerminal({ name: "Mine", cwd: vscode.workspace.rootPath });
      terminal.sendText("a\nb");
      terminal.show(true);
      const pid = await terminal.processId;
      const gone = new Promise((resolve) => vscode.window.onDidCloseTerminal(resolve));
      const before = vscode.window.terminals.length;
      terminal.dispose();
      const { exitStatus } = await gone;
      const after = vscode.window.terminals.length;
      vscode.window.showInformationMessage(`terminal ${pid} ${before} ${after} ${exitStatus.code}`);
    }),
  );
  // A terminal it writes to itself: with limits too, since it runs nothing.
  add(
    vscode.commands.registerCommand("sample.pty", async () => {
      const wrote = new vscode.EventEmitter();
      const closed = new vscode.EventEmitter();
      const named = new vscode.EventEmitter();
      const sized = new vscode.EventEmitter();
      const heard = [];
      let opened;
      const pty = {
        onDidWrite: wrote.event,
        onDidClose: closed.event,
        onDidChangeName: named.event,
        onDidOverrideDimensions: sized.event,
        open(size) {
          opened = size;
          wrote.fire("hello \x1b[31mred\x1b[0m\r\n");
          // More than one piece: it goes in several, in order.
          wrote.fire("x".repeat(20000) + "\ud83d\ude00");
          named.fire("Renamed");
          sized.fire({ columns: 50, rows: 10 });
          // Shown again once it is there.
          terminal.show(true);
        },
        close: () => heard.push("closed"),
        handleInput(data) {
          heard.push(JSON.stringify(data));
          if (data === "q") closed.fire(7);
        },
        setDimensions: ({ columns, rows }) => heard.push(`${columns}x${rows}`),
      };
      const gone = new Promise((resolve) => vscode.window.onDidCloseTerminal(resolve));
      const terminal = vscode.window.createTerminal({ name: "Writer", pty });
      terminal.sendText("hi");
      terminal.show();
      const pid = await terminal.processId;
      const { exitStatus } = await gone;
      const about = [pid, JSON.stringify(opened), heard.join(" "), exitStatus.code, exitStatus.reason];
      vscode.window.showInformationMessage(`pty ${about.join(" ")} ${vscode.window.terminals.length}`);
    }),
  );

  // Tasks: it says what they run, and the editor runs them.
  const echo = (word) => {
    const quoted = { value: "a b", quoting: vscode.ShellQuoting.Strong };
    const execution = new vscode.ShellExecution("echo", [word, quoted], { cwd: "${workspaceFolder}" });
    const task = new vscode.Task({ type: "sample", word }, vscode.TaskScope.Workspace, `say ${word}`, "sample", execution, "$tsc");
    task.group = vscode.TaskGroup.Build;
    task.presentationOptions = { reveal: vscode.TaskRevealKind.Silent };
    return task;
  };
  // One it runs itself: its terminal shows what it writes, and it ends with a code.
  const own = new vscode.CustomExecution(async (definition) => {
    const wrote = new vscode.EventEmitter();
    const closed = new vscode.EventEmitter();
    return {
      onDidWrite: wrote.event,
      onDidClose: closed.event,
      open(size) {
        wrote.fire(`custom ${definition.word} ${size.columns}x${size.rows}\r\n`);
        closed.fire(4);
      },
      close() {},
    };
  });
  add(
    vscode.tasks.registerTaskProvider("sample", {
      provideTasks: () => [
        echo("hello"),
        echo("bye"),
        new vscode.Task({ type: "sample", word: "own" }, vscode.TaskScope.Workspace, "own", "sample", own),
      ],
      resolveTask: (task) =>
        task.definition.word === "resolved"
          ? new vscode.Task(task.definition, vscode.TaskScope.Workspace, task.name, "sample", new vscode.ProcessExecution("node", ["-v"]))
          : undefined,
    }),
    vscode.tasks.onDidStartTaskProcess(({ execution, processId }) =>
      vscode.window.showInformationMessage(`task ${execution.task.name} started ${processId}`),
    ),
    vscode.tasks.onDidEndTaskProcess(({ execution, exitCode }) =>
      vscode.window.showInformationMessage(`task ${execution.task.name} ended ${exitCode} ${vscode.tasks.taskExecutions.length}`),
    ),
    vscode.commands.registerCommand("sample.task", async () => {
      const found = await vscode.tasks.fetchTasks({ type: "sample" });
      const execution = await vscode.tasks.executeTask(found[0]);
      vscode.window.showInformationMessage(`running ${vscode.tasks.taskExecutions.length} of ${found.length}: ${execution.task.name}`);
      execution.terminate();
      // One it runs itself.
      const mine = await vscode.tasks.executeTask(found[2]);
      vscode.window.showInformationMessage(`running own: ${mine.task.name}`);
    }),
  );

  // Web pages: one in the side bar, one in a tab.
  add(
    vscode.window.registerWebviewViewProvider("sample.page", {
      resolveWebviewView(view) {
        view.webview.options = { enableScripts: true, localResourceRoots: [context.extensionUri] };
        const script = view.webview.asWebviewUri(vscode.Uri.joinPath(context.extensionUri, "a b.js"));
        view.webview.html = `<script src="${script}"></script>`;
        view.webview.onDidReceiveMessage(({ bytes }) => view.webview.postMessage({ back: bytes }));
        view.onDidChangeVisibility(() => vscode.window.showInformationMessage(`page seen: ${view.visible}`));
        view.title = "Named by its page";
        // Never done, as some real ones.
        return new Promise(() => {});
      },
    }),
    vscode.window.registerWebviewViewProvider("elsewhere.page", { resolveWebviewView() {} }),
    // Its tabs come back after a restart, with what they stored.
    vscode.window.registerWebviewPanelSerializer("tab", {
      async deserializeWebviewPanel(panel, state) {
        panel.webview.html = `back ${JSON.stringify(state)} as ${panel.title}`;
      },
    }),
  );
  // Editors of its own: of text the editor keeps, which it changes with an edit; and of a
  // document of its own, whose changes it tells.
  add(
    vscode.window.registerCustomEditorProvider("sample.text", {
      async resolveCustomTextEditor(document, panel) {
        panel.webview.html = `text ${document.getText().split("\n")[0]}`;
        const edit = new vscode.WorkspaceEdit();
        edit.insert(document.uri, new vscode.Position(0, 0), "edited ");
        await vscode.workspace.applyEdit(edit);
      },
    }),
  );
  const changes = new vscode.EventEmitter();
  const say = (what) => vscode.window.showInformationMessage(what);
  add(
    vscode.window.registerCustomEditorProvider(
      "sample.doc",
      {
        onDidChangeCustomDocument: changes.event,
        openCustomDocument: (uri) => ({ uri, dispose: () => say(`document of ${path.basename(uri.fsPath)} done`) }),
        resolveCustomEditor(document, panel) {
          panel.webview.html = `document ${path.basename(document.uri.fsPath)}`;
          changes.fire({ document, label: "one", undo: () => say("undid one"), redo: () => say("redid one") });
        },
        // Saving writes its file, also without full access; any other file it may not.
        async saveCustomDocument(document) {
          await vscode.workspace.fs.writeFile(document.uri, Buffer.from("saved"));
          const other = vscode.Uri.file(path.join(path.dirname(document.uri.fsPath), "other.txt"));
          const wrote = await vscode.workspace.fs.writeFile(other, Buffer.from("x")).then(
            () => "OPEN",
            (error) => error.code,
          );
          say(`saved the document; other file ${wrote}`);
        },
        revertCustomDocument: () => say("reverted the document"),
      },
      { webviewOptions: { retainContextWhenHidden: true } },
    ),
  );
  // One it does not name is not used.
  add(vscode.window.registerCustomEditorProvider("sample.unnamed", { resolveCustomTextEditor() {} }));
  add(
    vscode.commands.registerCommand("sample.tab", () => {
      const panel = vscode.window.createWebviewPanel("tab", "A Tab", vscode.ViewColumn.Beside);
      panel.webview.html = "first";
      panel.webview.html = "second";
      panel.webview.postMessage("early");
      panel.title = "Another Name";
      panel.onDidDispose(() => vscode.window.showInformationMessage(`tab closed: ${panel.visible}`));
      panel.onDidChangeViewState(({ webviewPanel }) =>
        vscode.window.showInformationMessage(`tab active: ${webviewPanel.active}`),
      );
    }),
  );

  // What only works with full access, one line for each.
  add(
    vscode.commands.registerCommand("sample.reach", async () => {
      const out = vscode.window.createOutputChannel("Reach");
      const outside = path.join(context.extensionPath, "..", "..", "secret.txt");
      const attempt = async (name, run) => {
        try {
          out.appendLine(`${name}=OPEN ${await run()}`);
        } catch (error) {
          out.appendLine(`${name}=${error.code ?? error.message}`);
        }
      };
      const own = path.join(context.globalStorageUri.fsPath, "own.txt");
      await attempt("own", () => (fs.writeFileSync(own, "mine"), fs.readFileSync(own, "utf8")));
      await attempt("temporary", () => fs.writeFileSync(path.join(os.tmpdir(), "t.txt"), "t"));
      await attempt("project", () => fs.readdirSync(vscode.workspace.rootPath).length > 0);
      await attempt("read", () => fs.readFileSync(outside, "utf8"));
      await attempt("write", () => fs.writeFileSync(path.join(vscode.workspace.rootPath, "new.txt"), "x"));
      await attempt("write-program", () => fs.writeFileSync(path.join(context.extensionPath, "x.js"), "x"));
      await attempt("write-api", () =>
        vscode.workspace.fs.writeFile(vscode.Uri.file(path.join(vscode.workspace.rootPath, "new.txt")), Buffer.from("x")),
      );
      await attempt("start", () => require("child_process").execFileSync(process.execPath, ["-v"]).length > 0);
      await attempt("start-binding", () => process.binding("spawn_sync").spawn({ file: "node", args: ["-v"] }));
      await attempt("thread", () => new (require("worker_threads").Worker)("1", { eval: true }).unref());
      await attempt("inspector", () => require("inspector").open(0));
      await attempt("network", () => fetch("http://127.0.0.1:9"));
      await attempt("environment", () => process.env.SAMPLE_SECRET ?? "nothing");
      await attempt("marks", () => vscode.window.registerFileDecorationProvider({}) && "a stand-in");
      await attempt("other-view", () => vscode.window.registerTreeDataProvider("other.view", {}));
    }),
  );
  return { answer: 42 };
};
exports.deactivate = () => {};
