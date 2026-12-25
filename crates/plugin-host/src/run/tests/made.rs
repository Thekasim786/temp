//! Makes plugins from WebAssembly's text form, as a compiler would.

use std::path::PathBuf;

use wit_component::{StringEncoding, embed_component_metadata};

/// A plugin whose `run` has the body `body`, as a compiler would make it.
///
/// Its parameters are: command (0, 1), file (2, 3, 4), language (5, 6), text (7, 8),
/// selections (9, 10), tab size (11), spaces (12); strings are an address and a length.
/// It returns the address of its answer, for which 64 bytes at 16 are free (they are 0: an
/// answer without edits or message). `$fail` answers with an error.
pub fn plugin(imports: &str, body: &str) -> Vec<u8> {
    module("plugin", imports, body, "")
}

/// A plugin for `world`, with `more` functions.
pub fn module(world: &str, imports: &str, body: &str, more: &str) -> Vec<u8> {
    let text = format!(
        r#"(module
            {imports}
            (memory (export "memory") 2)
            (global $free (mut i32) (i32.const 65536))
            (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                (local $at i32)
                (local.set $at (i32.and (i32.add (global.get $free) (i32.const 7)) (i32.const -8)))
                (global.set $free (i32.add (local.get $at) (local.get 3)))
                (if (i32.gt_u (global.get $free) (i32.mul (memory.size) (i32.const 65536)))
                    (then (if (i32.eq (memory.grow (i32.const 100)) (i32.const -1))
                        (then unreachable))))
                (local.get $at))
            (func $fail (param i32 i32) (result i32)
                (i32.store8 (i32.const 16) (i32.const 1))
                (i32.store (i32.const 20) (local.get 0))
                (i32.store (i32.const 24) (local.get 1))
                (i32.const 16))
            (data (i32.const 1024) "a.txt")
            (data (i32.const 1040) "../secret.txt")
            (func (export "run")
                (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
                {body})
            {more})"#
    );
    let mut module = wat::parse_str(text).unwrap();
    let mut resolve = wit_parser::Resolve::default();
    let (package, _) = resolve
        .push_path(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("wit"))
        .unwrap();
    let world = resolve.select_world(&[package], Some(world)).unwrap();
    embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8, false).unwrap();
    module
}
