//! What a file declares: its classes, functions, headings and so on, read from the
//! syntax tree. It works without a language server, in every language with a grammar
//! that names declarations as nearly all of them do ([`KINDS`]).

use std::ops::Range;

use ropey::Rope;
use tree_sitter::{Language, Node, Tree};

use crate::Syntax;

/// The most symbols listed for a file, and the longest name kept.
const MAX_SYMBOLS: usize = 10_000;
const MAX_NAME: usize = 200;
/// The most nodes looked at: enough for every file that is highlighted, unless it is one
/// enormous table of data.
const MAX_NODES: usize = 5_000_000;
/// How deep a name is looked for inside a C declarator.
const MAX_NAME_DEPTH: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Interface,
    Module,
    Type,
    Constant,
    /// A section of a document: a heading, a table in TOML, a rule in CSS, a key.
    Section,
}

impl SymbolKind {
    pub fn name(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Interface => "interface",
            SymbolKind::Module => "module",
            SymbolKind::Type => "type",
            SymbolKind::Constant => "constant",
            SymbolKind::Section => "section",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// How many of the symbols before it hold it.
    pub depth: usize,
    /// Byte offset of its name.
    pub start: usize,
    /// The bytes of all of it.
    pub range: Range<usize>,
}

/// How the name of a declaration is found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Named {
    /// The `name` field, or else its first child that is a name.
    Name,
    /// The same, but only with a body: without one it is a mention, as `struct a *b` is.
    NameWithBody,
    /// Inside the `declarator` field.
    Declarator,
    /// All of its first line, up to its body.
    FirstLine,
    /// The heading's text.
    Heading,
    /// The `key` field, for keys that hold something of several lines.
    Key,
    /// The `name` field, if the `value` field is a function or class.
    FunctionValue,
}

/// Which nodes declare something, by the names grammars give them.
const KINDS: &[(&str, SymbolKind, Named)] = {
    use Named::*;
    use SymbolKind::*;
    &[
        ("function_definition", Function, Declarator),
        ("function_declaration", Function, Name),
        ("function_item", Function, Name),
        ("function_signature_item", Function, Name),
        ("function_signature", Function, Name),
        ("generator_function_declaration", Function, Name),
        ("local_function_statement", Function, Name),
        ("function_statement", Function, Name),
        ("macro_definition", Function, Name),
        ("preproc_function_def", Function, Name),
        ("variable_declarator", Function, FunctionValue),
        ("method_definition", Method, Name),
        ("method_declaration", Method, Name),
        ("method_signature", Method, Name),
        ("abstract_method_signature", Method, Name),
        ("constructor_declaration", Method, Name),
        ("method", Method, Name),
        ("singleton_method", Method, Name),
        ("public_field_definition", Method, FunctionValue),
        ("class_definition", Class, Name),
        ("class_declaration", Class, Name),
        ("abstract_class_declaration", Class, Name),
        ("class_specifier", Class, NameWithBody),
        ("class", Class, NameWithBody),
        ("object_declaration", Class, Name),
        ("object_definition", Class, Name),
        ("record_declaration", Class, Name),
        ("mixin_declaration", Class, Name),
        ("extension_declaration", Class, Name),
        ("struct_item", Struct, Name),
        ("struct_declaration", Struct, Name),
        ("struct_specifier", Struct, NameWithBody),
        ("union_item", Struct, Name),
        ("union_specifier", Struct, NameWithBody),
        ("enum_item", Enum, Name),
        ("enum_declaration", Enum, Name),
        ("enum_definition", Enum, Name),
        ("enum_specifier", Enum, NameWithBody),
        ("interface_declaration", Interface, Name),
        ("trait_item", Interface, Name),
        ("trait_declaration", Interface, Name),
        ("trait_definition", Interface, Name),
        ("protocol_declaration", Interface, Name),
        ("mod_item", Module, NameWithBody),
        ("module", Module, NameWithBody),
        ("internal_module", Module, Name),
        ("namespace_definition", Module, NameWithBody),
        ("namespace_declaration", Module, Name),
        ("impl_item", Module, FirstLine),
        ("type_item", Type, Name),
        ("type_spec", Type, Name),
        ("type_alias_declaration", Type, Name),
        ("type_alias", Type, Name),
        ("type_definition", Type, Declarator),
        ("alias_declaration", Type, Name),
        ("const_item", Constant, Name),
        ("static_item", Constant, Name),
        ("atx_heading", Section, Heading),
        ("setext_heading", Section, Heading),
        ("rule_set", Section, FirstLine),
        ("media_statement", Section, FirstLine),
        ("keyframes_statement", Section, FirstLine),
        ("table", Section, FirstLine),
        ("table_array_element", Section, FirstLine),
        ("pair", Section, Key),
        ("block_mapping_pair", Section, Key),
    ]
};

/// Reads the symbols, off the UI thread. Holds its own copies (cheap to make).
pub struct OutlineJob {
    trees: Vec<Tree>,
    rope: Rope,
}

impl Syntax {
    /// `None` for a language without a grammar, or before the first parse.
    pub fn outline(&self, rope: &Rope) -> Option<OutlineJob> {
        let mut trees = vec![self.tree.clone()?];
        // The scripts in a page are part of it; the examples in a text are not.
        if self.config.name != "Markdown" {
            trees.extend((self.embedded.iter()).filter_map(|piece| piece.tree().cloned()));
        }
        Some(OutlineJob {
            trees,
            rope: rope.clone(),
        })
    }
}

impl OutlineJob {
    /// The symbols in the order of the text.
    pub fn run(self) -> Vec<Symbol> {
        let mut found = Vec::new();
        for tree in &self.trees {
            collect(tree, &self.rope, &mut found);
        }
        if self.trees.len() > 1 {
            found.sort_by_key(|s| s.range.start);
        }
        found
    }
}

fn collect(tree: &Tree, rope: &Rope, found: &mut Vec<Symbol>) {
    let first = found.len();
    let kinds = Kinds::new(&tree.language());
    // The ends of the symbols around the node, and for headings their levels.
    let mut around: Vec<(usize, usize)> = Vec::new();
    let mut headings: Vec<usize> = Vec::new();
    let mut cursor = tree.walk();
    for _ in 0..MAX_NODES {
        let node = cursor.node();
        if let Some((kind, named)) = kinds.get(&node)
            && let Some((name, start)) = name_of(node, named, rope)
        {
            around.retain(|&(_, end)| end > node.start_byte());
            let mut kind = kind;
            let mut depth = around.len();
            if named == Named::Heading {
                let level = heading_level(node);
                headings.retain(|&above| above < level);
                depth = headings.len();
                headings.push(level);
            } else if kind == SymbolKind::Function
                && around
                    .last()
                    .is_some_and(|&(i, _)| holds_methods(found[i].kind))
            {
                kind = SymbolKind::Method;
            }
            around.push((found.len(), node.end_byte()));
            found.push(Symbol {
                name,
                kind,
                depth,
                start,
                range: node.byte_range(),
            });
            if found.len() - first >= MAX_SYMBOLS {
                return;
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn holds_methods(kind: SymbolKind) -> bool {
    use SymbolKind::*;
    matches!(kind, Class | Struct | Enum | Interface | Module)
}

/// [`KINDS`] by the numbers this grammar gives them.
struct Kinds(Vec<Option<(SymbolKind, Named)>>);

impl Kinds {
    fn new(language: &Language) -> Self {
        let mut table = vec![None; language.node_kind_count()];
        for (id, slot) in table.iter_mut().enumerate() {
            let id = id as u16;
            if !language.node_kind_is_named(id) {
                continue;
            }
            let name = language.node_kind_for_id(id);
            *slot = (KINDS.iter())
                .find(|(kind, ..)| Some(*kind) == name)
                .map(|&(_, kind, named)| (kind, named));
        }
        Self(table)
    }

    fn get(&self, node: &Node) -> Option<(SymbolKind, Named)> {
        self.0.get(node.kind_id() as usize).copied().flatten()
    }
}

/// The name of the declaration `node`, and where it is.
fn name_of(node: Node, named: Named, rope: &Rope) -> Option<(String, usize)> {
    let text = |node: Node| {
        let text = tidy(rope, node.byte_range());
        (!text.is_empty()).then(|| (text, node.start_byte()))
    };
    match named {
        Named::Name => text(name_node(node)?),
        Named::NameWithBody => {
            let has_body = (node.child_by_field_name("body")).is_some()
                || children(node).any(|c| c.kind().contains("body") || c.kind().contains("block"));
            text(name_node(node).filter(|_| has_body)?)
        }
        Named::Declarator => {
            let Some(mut inner) = node.child_by_field_name("declarator") else {
                return text(name_node(node)?);
            };
            for _ in 0..MAX_NAME_DEPTH {
                let next = (inner.child_by_field_name("declarator"))
                    .or_else(|| children(inner).find(|c| c.kind().ends_with("declarator")));
                match next {
                    Some(next) => inner = next,
                    None => break,
                }
            }
            text(inner)
        }
        Named::FirstLine => {
            let end = (node.child_by_field_name("body"))
                .or_else(|| children(node).find(|c| c.kind().contains("block")))
                .map_or(node.end_byte(), |body| body.start_byte());
            let line = rope.byte_to_line(node.start_byte().min(rope.len_bytes())) + 1;
            let line_end = rope.line_to_byte(line.min(rope.len_lines()));
            let name = tidy(rope, node.start_byte()..end.min(line_end));
            let name = name.trim_end_matches(['{', ',']).trim_end().to_owned();
            (!name.is_empty()).then(|| (name, node.start_byte()))
        }
        Named::Heading => {
            let content = (node.child_by_field_name("heading_content"))
                .or_else(|| children(node).find(|c| matches!(c.kind(), "inline" | "paragraph")))?;
            text(content)
        }
        Named::Key => {
            let several = node.end_position().row > node.start_position().row;
            let key = node.child_by_field_name("key").filter(|_| several)?;
            let (name, start) = text(key)?;
            let bare = name.trim_matches(['"', '\'']).to_owned();
            (!bare.is_empty()).then_some((bare, start))
        }
        Named::FunctionValue => {
            let value = node.child_by_field_name("value")?;
            let function = matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "function" | "generator_function"
            );
            text(name_node(node).filter(|_| function)?)
        }
    }
}

fn name_node(node: Node) -> Option<Node> {
    node.child_by_field_name("name").or_else(|| {
        children(node).find(|c| {
            let kind = c.kind();
            kind.ends_with("identifier") || matches!(kind, "name" | "constant")
        })
    })
}

/// The named children, not past the first few hundred: names come first.
fn children(node: Node) -> impl Iterator<Item = Node> {
    // One walk: asking a node for its next sibling searches from the top each time.
    let found: Vec<Node> = (node.named_children(&mut node.walk())).take(300).collect();
    found.into_iter()
}

fn heading_level(node: Node) -> usize {
    // `atx_h2_marker`, `setext_h1_underline`.
    (0..node.child_count())
        .filter_map(|i| node.child(i))
        .find_map(|c| {
            let (_, after) = c.kind().split_once("_h")?;
            after.chars().next()?.to_digit(10)
        })
        .map_or(1, |level| level as usize)
}

/// The text of `range` on one line, not longer than [`MAX_NAME`].
fn tidy(rope: &Rope, range: Range<usize>) -> String {
    let end = range.end.min(rope.len_bytes());
    let slice = rope.byte_slice(range.start.min(end)..end);
    let mut name = String::new();
    let (mut length, mut space) = (0, false);
    for c in slice.chars().take(MAX_NAME * 4) {
        if c.is_whitespace() || c.is_control() {
            space = !name.is_empty();
            continue;
        }
        if length >= MAX_NAME {
            name.push('\u{2026}');
            break;
        }
        if std::mem::take(&mut space) {
            name.push(' ');
        }
        name.push(c);
        length += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(language: &str, text: &str) -> Vec<Symbol> {
        let rope = Rope::from_str(text);
        let config = crate::language_by_name(language)
            .unwrap_or_else(|| panic!("no {language}"))
            .load()
            .unwrap();
        let mut syntax = Syntax::new(config, &rope).unwrap();
        syntax.reparse(&rope);
        syntax.outline(&rope).unwrap().run()
    }

    /// One line per symbol: indented by depth, its kind, its name.
    fn listed(language: &str, text: &str) -> String {
        let symbols = outline(language, text);
        for s in &symbols {
            assert!(s.range.contains(&s.start), "{s:?}");
        }
        (symbols.iter())
            .map(|s| format!("{}{:?} {}\n", "  ".repeat(s.depth), s.kind, s.name))
            .collect()
    }

    #[test]
    fn rust() {
        let text = "mod a;\nmod b {\n    pub struct S<T> { x: T }\n    impl<T> Clone for S<T> {\n        fn clone(&self) -> Self { fn inner() {} todo!() }\n    }\n}\nconst N: u8 = 1;\ntrait T { fn f(); }\nenum E { A }\nmacro_rules! m { () => {} }\n";
        assert_eq!(
            listed("Rust", text),
            "Module b\n  Struct S\n  Module impl<T> Clone for S<T>\n    Method clone\n      Function inner\nConstant N\nInterface T\n  Method f\nEnum E\nFunction m\n"
        );
    }

    #[test]
    fn python_and_ruby() {
        let text = "class A(B):\n    @property\n    def x(self):\n        pass\n\nasync def main():\n    pass\n";
        assert_eq!(
            listed("Python", text),
            "Class A\n  Method x\nFunction main\n"
        );
        let text =
            "module M\n  class A < B\n    def x\n    end\n    def self.y\n    end\n  end\nend\n";
        assert_eq!(
            listed("Ruby", text),
            "Module M\n  Class A\n    Method x\n    Method y\n"
        );
    }

    #[test]
    fn javascript_and_typescript() {
        let text = "function a() {}\nconst b = () => {};\nconst c = 5;\nclass D { e() {} f = () => 1 }\nlet g = function* () {};\n";
        assert_eq!(
            listed("JavaScript", text)
                .lines()
                .take(4)
                .collect::<Vec<_>>(),
            ["Function a", "Function b", "Class D", "  Method e"]
        );
        let text = "interface I { m(): void }\ntype T = string;\nenum E { A }\nnamespace N { export function f(x: number) {} }\nabstract class C { abstract g(): void; }\n";
        assert_eq!(
            listed("TypeScript", text),
            "Interface I\n  Method m\nType T\nEnum E\nModule N\n  Method f\nClass C\n  Method g\n"
        );
    }

    #[test]
    fn c_and_its_relatives() {
        let text = "struct s { int x; };\nstruct s *make(int a) { struct s *b; return b; }\ntypedef int number;\nenum e { A };\n#define TWICE(x) ((x) * 2)\n";
        assert_eq!(
            listed("C", text),
            "Struct s\nFunction make\nType number\nEnum e\nFunction TWICE\n"
        );
        let text = "namespace n {\nclass C {\n  void in() {}\n};\nvoid C::out() {}\n}\n";
        assert_eq!(
            listed("C++", text),
            "Module n\n  Class C\n    Method in\n  Method C::out\n"
        );
        let text = "namespace N { public class C { public C() {} void M() {} } interface I {} }";
        assert_eq!(
            listed("C#", text),
            "Module N\n  Class C\n    Method C\n    Method M\n  Interface I\n"
        );
        let text = "class C { C() {} int m() { return 1; } enum E { A } }\nrecord R(int x) {}\n";
        assert_eq!(
            listed("Java", text),
            "Class C\n  Method C\n  Method m\n  Enum E\nClass R\n"
        );
    }

    #[test]
    fn go_php_kotlin() {
        let text = "package p\ntype S struct{}\nfunc (s *S) M() {}\nfunc f() {}\n";
        assert_eq!(listed("Go", text), "Type S\nMethod M\nFunction f\n");
        let text = "<?php\nclass A { function b() {} }\nfunction c() {}\n";
        assert_eq!(listed("PHP", text), "Class A\n  Method b\nFunction c\n");
        let text = "class A { fun b() {} }\nobject O\nfun c() {}\n";
        assert_eq!(
            listed("Kotlin", text),
            "Class A\n  Method b\nClass O\nFunction c\n"
        );
    }

    #[test]
    fn documents_and_data() {
        let text = "# One\n\ntext\n\n## Two\n\n```rust\nfn no() {}\n```\n\n### Three\n\n## Four\n";
        assert_eq!(
            listed("Markdown", text),
            "Section One\n  Section Two\n    Section Three\n  Section Four\n"
        );
        let text = ".a, .b {\n  color: red;\n}\n@media print {\n  p { x: y; }\n}\n";
        assert_eq!(
            listed("CSS", text),
            "Section .a, .b\nSection @media print\n  Section p\n"
        );
        assert_eq!(
            listed("JSON", "{\n  \"a\": {\n    \"b\": 1\n  },\n  \"c\": 2\n}\n"),
            "Section a\n"
        );
        assert_eq!(
            listed("TOML", "[package]\nname = \"x\"\n\n[[bin]]\nname = \"y\"\n"),
            "Section [package]\nSection [[bin]]\n"
        );
        assert_eq!(listed("YAML", "a:\n  b: 1\nc: 2\n"), "Section a\n");
    }

    #[test]
    fn scripts_in_a_page_and_broken_text() {
        let text =
            "<script>\nfunction a() {}\n</script>\n<p>x</p>\n<script>function b() {}</script>\n";
        assert_eq!(listed("HTML", text), "Function a\nFunction b\n");
        for text in ["", "fn", "struct {", "impl", "fn (((", "#"] {
            outline("Rust", text);
        }
        let name = "x".repeat(1000);
        let found = outline("Rust", &format!("fn {name}() {{}}"));
        assert_eq!(found[0].name.chars().count(), MAX_NAME + 1);
    }

    #[test]
    fn there_is_a_limit() {
        let text = "fn f() {}\n".repeat(MAX_SYMBOLS + 10);
        assert_eq!(outline("Rust", &text).len(), MAX_SYMBOLS);
    }
}
