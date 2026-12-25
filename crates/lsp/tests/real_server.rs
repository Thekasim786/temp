//! Talks to a real rust-analyzer, when one is installed. Ignored by default (CI
//! machines may not have it); run with `cargo test -p lsp -- --ignored`.

use std::time::{Duration, Instant};

use futures::StreamExt;
use jsonrpc::process;
use lsp::{Incoming, server, uri};
use serde_json::json;

#[test]
#[ignore]
fn rust_analyzer_starts_reports_diagnostics_and_shuts_down() {
    let Some(program) = process::find_program("rust-analyzer") else {
        eprintln!("rust-analyzer not installed; skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("lsp-real-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let text = "fn main() {\n    let x: u32 = \"no\";\n}\n";
    std::fs::write(dir.join("src").join("main.rs"), text).unwrap();
    let root = std::fs::canonicalize(&dir).unwrap();
    let root = text::normalize_path(&root);

    let mut conn = server::start(&program, &[], &root).unwrap();
    futures::executor::block_on(async {
        let (_result, features) = server::initialize(&conn.client, &root, None).await.unwrap();
        assert_eq!(
            features.encoding,
            lsp::Encoding::Utf8,
            "we offer UTF-8 first"
        );
        assert!(features.hover && features.definition && features.completion.is_some());
        let file_uri = uri::from_path(&root.join("src").join("main.rs")).unwrap();
        conn.client
            .notify_raw(
                "textDocument/didOpen",
                json!({ "textDocument": { "uri": file_uri, "languageId": "rust", "version": 1, "text": text } }),
            )
            .unwrap();
        // Wait (bounded) for diagnostics naming the type mismatch.
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut found = false;
        while Instant::now() < deadline && !found {
            let Some(msg) = conn.incoming.next().await else {
                break;
            };
            match msg {
                Incoming::Notification { method, params }
                    if method == "textDocument/publishDiagnostics" =>
                {
                    let path = uri::to_path(params["uri"].as_str().unwrap()).unwrap();
                    assert_eq!(path, root.join("src").join("main.rs"));
                    found = params["diagnostics"]
                        .as_array()
                        .is_some_and(|d| d.iter().any(|d| d["range"]["start"]["line"] == 1));
                }
                Incoming::Request { id, .. } => {
                    conn.client.respond(id, Ok(json!([null]))).unwrap();
                }
                _ => {}
            }
        }
        assert!(found, "no diagnostics for line 2");
        server::shutdown(&conn.client).await;
    });
    // It exits by itself after "exit".
    let deadline = Instant::now() + Duration::from_secs(10);
    while conn.process.exited().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(conn.process.exited().is_some(), "still running after exit");
    std::fs::remove_dir_all(&dir).ok();
}
