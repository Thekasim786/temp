//! What is put into a page before its own scripts run.

use std::collections::BTreeMap;

use serde::Serialize;

const PAGE: &str = include_str!("page.js");

/// How the editor looks, for pages that want to look like it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Look {
    /// The class of the page's body: `vscode-dark` or `vscode-light`.
    pub kind: &'static str,
    pub name: String,
    /// Behind the page, also before there is one: red, green and blue.
    #[serde(skip)]
    pub background: [u8; 3],
    /// CSS variables: `--vscode-editor-background`.
    pub variables: BTreeMap<String, String>,
    /// Rules for what a page does not style itself.
    pub style: String,
}

impl Look {
    fn json(&self) -> String {
        // Texts only: this does not fail.
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    /// The message that gives a page a new look.
    pub(crate) fn message(&self) -> String {
        format!("l{}", self.json())
    }
}

/// The script for a page that may run some. `state`: JSON it stored before; `(network,
/// undo)`: whether it has the network, and whether its Undo and Redo are the editor's;
/// `mark`: what it puts before what the user did, which the page itself never sees.
pub(crate) fn for_page(
    look: &Look,
    state: Option<&str>,
    (network, undo): (bool, bool),
    mark: &str,
) -> String {
    let state = serde_json::to_string(&state).unwrap_or_else(|_| "null".into());
    let mark = serde_json::to_string(mark).unwrap_or_else(|_| "\"\"".into());
    let look = look.json();
    // A comment before a function would end up inside the brackets, which is fine.
    format!(
        "\"use strict\";({PAGE})({{ network: {network}, undo: {undo}, state: {state}, look: {look}, mark: {mark} }})"
    )
}

/// The same look for a page without scripts of its own; run from outside.
pub(crate) fn for_still_page(look: &Look) -> String {
    let look = look.json();
    format!(
        "(() => {{ const look = {look};
         const style = new CSSStyleSheet();
         style.replaceSync(`@layer knurl {{ ${{look.style}} }}`);
         document.adoptedStyleSheets = [style];
         for (const name in look.variables)
           document.documentElement.style.setProperty(name, look.variables[name]);
         document.body?.classList.remove('vscode-light', 'vscode-dark');
         document.body?.classList.add(look.kind); }})()"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_pages_stored_stays_text() {
        let look = Look {
            kind: "vscode-dark",
            name: "\"});alert(1)//".into(),
            ..Look::default()
        };
        let script = for_page(&look, Some(r#"{"a":"\"});x("}"#), (false, true), "0f");
        assert!(
            script.contains(r#"state: "{\"a\":\"\\\"});x(\"}""#),
            "{script}"
        );
        assert!(script.contains(r#""name":"\"});alert(1)//""#));
        assert!(for_page(&look, None, (true, false), "0f").contains("state: null"));
        assert!(script.contains(r#"mark: "0f""#));
        assert!(script.contains("network: false, undo: true"));
    }
}
