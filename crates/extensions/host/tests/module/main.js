import * as vscode from "vscode";
import { window } from "vscode";

export function activate() {
  const { answer } = vscode.extensions.getExtension("test.sample").exports;
  window.createOutputChannel("Module").appendLine(`the other says ${answer}`);
}
