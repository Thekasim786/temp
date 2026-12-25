//! Popular extensions whose work Knurl does itself.

/// The sentence for a language that a language server covers.
macro_rules! server {
    ($language:literal, $program:literal) => {
        concat!(
            $language,
            " support is built in; it uses ",
            $program,
            " when it is installed"
        )
    };
}

/// Claude Code's extension: its agent has a panel here.
pub const CLAUDE_CODE: &str = "anthropic.claude-code";

/// What to use instead of the extension `id`, as a sentence without its period.
pub fn built_in(id: &str) -> Option<&'static str> {
    Some(match id {
        "formulahendry.code-runner" => "running the current file is built in (Ctrl+Alt+N)",
        "esbenp.prettier-vscode" | "prettier.prettier-vscode" => {
            "formatting with Prettier is built in; it uses the project's own Prettier or a global one"
        }
        "usernamehw.errorlens" => "it is built in; View > Toggle Problems After Lines turns it on",
        "formulahendry.auto-rename-tag" => {
            "it is built in; \"Toggle Renaming Both Tags of a Pair\" in the command palette turns it on"
        }
        "editorconfig.editorconfig" => ".editorconfig files are followed without it",
        CLAUDE_CODE => {
            "Claude Code is built in: it is in the agent panel at the right (Ctrl+Alt+B)"
        }
        "rust-lang.rust-analyzer" => server!("Rust", "rust-analyzer"),
        "golang.go" => server!("Go", "gopls"),
        "ms-python.python" | "ms-pyright.pyright" => {
            "Python support is built in; it uses basedpyright or pyright when it is installed, \
             and installing the BasedPyright extension is one way to get it"
        }
        "ms-python.debugpy" => "debugging Python is built in; it uses the debugpy package",
        "llvm-vs-code-extensions.vscode-clangd" | "ms-vscode.cpptools" => {
            server!("C and C++", "clangd")
        }
        "vadimcn.vscode-lldb" => {
            "debugging with CodeLLDB is built in; it uses the codelldb program"
        }
        "redhat.java" => server!("Java", "jdtls"),
        "dart-code.dart-code" | "dart-code.flutter" => server!("Dart", "the Dart SDK"),
        "fwcd.kotlin" | "jetbrains.kotlin" => server!("Kotlin", "a Kotlin language server"),
        "swiftlang.swift-vscode" => server!("Swift", "sourcekit-lsp"),
        "bmewburn.vscode-intelephense-client" => server!("PHP", "intelephense"),
        "scalameta.metals" => server!("Scala", "metals"),
        "sumneko.lua" => server!("Lua", "lua-language-server"),
        "haskell.haskell" => server!("Haskell", "haskell-language-server"),
        "ocamllabs.ocaml-platform" => server!("OCaml", "ocamllsp"),
        "vue.volar" => {
            "Vue support is built in; it uses vue-language-server and typescript-language-server \
             when they are installed"
        }
        "svelte.svelte-vscode" => server!("Svelte", "svelteserver"),
        _ => return None,
    })
}
