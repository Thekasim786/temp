//! `knurl-plugin`: runs a WebAssembly plugin (ADR-030, ADR-031).
//!
//! ```text
//! knurl-plugin serve FILE           plugins::Requests on standard input, a Reply to
//!                                       each on output, until the input ends
//! knurl-plugin check FILE [tools] [views]
//!                                       whether FILE is a plugin this editor can run, and
//!                                       has those
//! ```
//!
//! It is a program of its own, so the editor carries no compiler, a plugin takes memory
//! only while it is used, and a fault in it or in the engine can't take the editor down.
//! The editor stops it if it takes too long, or isn't needed for a while.

mod run;

use std::path::Path;
use std::process::ExitCode;

use plugins::{MAX_REQUEST, Reply, Request, read_message, write_message};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let done = match args.as_slice() {
        [what, file] if what == "serve" => serve(Path::new(file)),
        [what, file, parts @ ..]
            if what == "check" && parts.iter().all(|p| p == "tools" || p == "views") =>
        {
            let has = |part: &str| parts.iter().any(|p| p == part);
            run::check(Path::new(file), has("tools"), has("views"))
        }
        _ => Err(
            "usage: knurl-plugin serve FILE | check FILE [tools] [views]\nThe editor starts it."
                .into(),
        ),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

fn serve(code: &Path) -> Result<(), String> {
    // Before the first request is there: the editor is still writing it.
    let plugin = run::Prepared::new(code);
    let mut requests = std::io::stdin().lock();
    let mut replies = std::io::stdout().lock();
    while let Some(request) = read_message(&mut requests, MAX_REQUEST)
        .map_err(|e| format!("The request could not be read: {e}"))?
    {
        let request: Request = serde_json::from_slice(&request)
            .map_err(|e| format!("The request could not be understood: {e}"))?;
        let reply = match &plugin {
            Ok(plugin) => plugin.run(request, run::TIME_LIMIT),
            Err(problem) => Err(problem.clone()),
        };
        let reply = reply.unwrap_or_else(|problem| Reply {
            result: Err(problem),
            log: Vec::new(),
        });
        let reply = serde_json::to_vec(&reply).map_err(|e| e.to_string())?;
        write_message(&mut replies, &reply).map_err(|e| e.to_string())?;
    }
    Ok(())
}
