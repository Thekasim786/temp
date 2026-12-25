// Names no event: opening its view starts it.
const { window, TreeItem } = require("vscode");

exports.activate = () => {
  try {
    window.createWebviewPanel("later", "Later", 1);
  } catch (error) {
    window.showInformationMessage(`later: ${error.message}`);
  }
  window.registerTreeDataProvider("later.view", {
    getTreeItem: (name) => new TreeItem(name),
    getChildren: () => ["started by its view"],
  });
};
