//! Debug adapters we know how to start, and connecting to one.
//!
//! - Adapters are programs found on PATH (absolute entries only, as for language
//!   servers) and started with an argument list, never a shell string.
//! - Some talk over their input and output; others listen on a local port, which we
//!   pick and then connect to on 127.0.0.1 only.
//! - VS Code's `"debugServer": <port>` connects to an adapter that is already
//!   running on this machine instead of starting one.
//! - The adapter and everything it starts form one process tree, killed together.
//! - An adapter may ask for more sessions (a browser tab, a worker, a Python
//!   subprocess): those reach the same adapter over another connection, see
//!   [`connect_child`].

use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::channel::mpsc;
use jsonrpc::process::{ServerProcess, StderrLog};
use serde_json::{Map, Value};

use crate::client::{Client, Incoming};

/// How long an adapter that listens on a port may take to start listening.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Most folders looked through for a project file, and the most read of it.
const MAX_CLIMB: usize = 64;
const MAX_PUBSPEC_BYTES: u64 = 256 * 1024;

/// The script of Microsoft's JavaScript debugger that speaks the protocol, and where
/// its release package has it.
const JS_DEBUG: &str = "dapDebugServer.js";
const JS_DEBUG_FOLDERS: &[&str] = &["", "src", "js-debug/src"];

/// Where to look for adapters that are not programs on PATH.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// The JavaScript debugger: `dapDebugServer.js`, or a folder its release was
    /// unpacked in. The first that has it is used.
    pub js_debug: Vec<PathBuf>,
}

/// A debug adapter we can start.
#[derive(Debug)]
pub struct AdapterSpec {
    /// The configuration `"type"`s it serves.
    pub types: &'static [&'static str],
    /// Shown to the user.
    pub name: &'static str,
    /// Sent as `adapterID` in `initialize`.
    pub adapter_id: &'static str,
    /// Programs tried on PATH, in order.
    pub programs: &'static [&'static str],
    /// Arguments; `{port}` is replaced by the port it should listen on, `{js-debug}`
    /// by the JavaScript debugger's script.
    pub args: &'static [&'static str],
    /// Listens on a port instead of talking over its input and output.
    pub tcp: bool,
    /// How to get it, for when it is not found.
    pub hint: &'static str,
}

pub const ADAPTERS: &[AdapterSpec] = &[
    AdapterSpec {
        types: &["debugpy", "python"],
        name: "debugpy",
        adapter_id: "debugpy",
        programs: &["python", "python3", "py"],
        args: &["-m", "debugpy.adapter"],
        tcp: false,
        hint: "Install it with: python -m pip install debugpy (or set \"python\" in the configuration to a Python that has it).",
    },
    AdapterSpec {
        types: &["lldb"],
        name: "CodeLLDB",
        adapter_id: "lldb",
        programs: &["codelldb"],
        args: &["--port", "{port}"],
        tcp: true,
        hint: "Put CodeLLDB's codelldb program (from its release package) on PATH.",
    },
    AdapterSpec {
        types: &["lldb-dap"],
        name: "lldb-dap",
        adapter_id: "lldb-dap",
        programs: &["lldb-dap", "lldb-vscode"],
        args: &[],
        tcp: false,
        hint: "lldb-dap comes with LLVM 18 or newer; put it on PATH.",
    },
    AdapterSpec {
        types: &["gdb"],
        name: "GDB",
        adapter_id: "gdb",
        programs: &["gdb"],
        args: &["--interpreter=dap"],
        tcp: false,
        hint: "GDB 14 or newer is needed; put it on PATH.",
    },
    AdapterSpec {
        types: &["go"],
        name: "Delve",
        adapter_id: "go",
        programs: &["dlv"],
        args: &["dap", "--listen", "127.0.0.1:{port}"],
        tcp: true,
        hint: "Install it with: go install github.com/go-delve/delve/cmd/dlv@latest",
    },
    AdapterSpec {
        types: &[
            "node",
            "pwa-node",
            "chrome",
            "pwa-chrome",
            "msedge",
            "pwa-msedge",
        ],
        name: "js-debug",
        adapter_id: "pwa-node",
        programs: &["node"],
        args: &["{js-debug}", "{port}", "127.0.0.1"],
        tcp: true,
        hint: "Install Node.js, or put node on PATH.",
    },
    AdapterSpec {
        types: &["dart"],
        name: "Dart",
        adapter_id: "dart",
        programs: &["dart"],
        args: &["debug_adapter"],
        tcp: false,
        hint: "It comes with the Dart SDK (and Flutter's); put dart on PATH.",
    },
    AdapterSpec {
        // Also used for "dart" configurations of Flutter projects.
        types: &["flutter"],
        name: "Flutter",
        adapter_id: "dart",
        programs: &["flutter"],
        args: &["debug_adapter"],
        tcp: false,
        hint: "It comes with the Flutter SDK; put flutter on PATH.",
    },
    AdapterSpec {
        types: &["coreclr"],
        name: "netcoredbg",
        adapter_id: "coreclr",
        programs: &["netcoredbg"],
        args: &["--interpreter=vscode"],
        tcp: false,
        hint: "Put netcoredbg (from its release package) on PATH.",
    },
    AdapterSpec {
        types: &["kotlin"],
        name: "Kotlin debug adapter",
        adapter_id: "kotlin",
        programs: &["kotlin-debug-adapter"],
        args: &[],
        tcp: false,
        hint: "Put kotlin-debug-adapter (from its release package) on PATH.",
    },
];

/// The adapter for configuration type `kind`.
pub fn adapter_for(kind: &str) -> Option<&'static AdapterSpec> {
    ADAPTERS.iter().find(|a| a.types.contains(&kind))
}

/// The adapter type for a "dart" configuration: Flutter projects need Flutter's own.
/// The project is the nearest one around the program, inside `cwd`.
fn dart_or_flutter(body: &Map<String, Value>, cwd: &Path) -> &'static str {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let base = text("cwd").map_or_else(|| cwd.to_path_buf(), |dir| cwd.join(dir));
    let start = match text("program") {
        Some(program) => base.join(program),
        None => base.join("pubspec.yaml"),
    };
    let pubspec = start
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(cwd))
        .take(MAX_CLIMB)
        .map(|dir| dir.join("pubspec.yaml"))
        .find(|p| p.is_file());
    let mut source = String::new();
    let read = pubspec
        .and_then(|p| std::fs::File::open(p).ok())
        .and_then(|f| f.take(MAX_PUBSPEC_BYTES).read_to_string(&mut source).ok());
    if read.is_some() && source.lines().any(|l| l.trim() == "sdk: flutter") {
        "flutter"
    } else {
        "dart"
    }
}

/// A connected adapter.
pub struct Connection {
    pub client: Client,
    pub incoming: mpsc::Receiver<Incoming>,
    /// The adapter process (none for `debugServer`): dropping it kills the adapter
    /// and everything it started.
    pub process: Option<ServerProcess>,
    pub adapter_id: String,
    pub name: String,
    /// The local port it listens on, where child sessions connect too.
    pub port: Option<u16>,
}

/// The name js-debug itself has for a configuration type: VS Code's older names stand
/// for the same debuggers.
fn js_kind(kind: &str) -> &str {
    match kind {
        "node" => "pwa-node",
        "chrome" => "pwa-chrome",
        "msedge" => "pwa-msedge",
        _ => kind,
    }
}

/// Starts (or, for `debugServer`, connects to) the adapter for a resolved
/// configuration, which is changed where the adapter needs it. Blocks for up to
/// [`CONNECT_TIMEOUT`]: call it off the UI thread.
pub fn connect(
    kind: &str,
    body: &mut Map<String, Value>,
    cwd: &Path,
    places: &Places,
) -> Result<Connection, String> {
    let spec = adapter_for(match kind {
        "dart" => dart_or_flutter(body, cwd),
        _ => kind,
    });
    let is_js = spec.is_some_and(|s| s.name == "js-debug");
    let adapter_id = if is_js {
        body.insert("type".into(), js_kind(kind).into());
        // It takes this as text only.
        if let Some(Value::Number(pid)) = body.get("processId") {
            let pid = pid.to_string();
            body.insert("processId".into(), pid.into());
        }
        // What "${workspaceFolder}" in js-debug's own defaults stands for.
        body.entry("__workspaceFolder")
            .or_insert_with(|| cwd.to_string_lossy().into());
        js_kind(kind)
    } else {
        spec.map_or(kind, |s| s.adapter_id)
    }
    .to_string();
    if let Some(port) = body.get("debugServer") {
        let port = port
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .ok_or("\"debugServer\" must be a port number")?;
        let stream = connect_tcp(&[v4(port)], Instant::now() + CONNECT_TIMEOUT, None)?;
        let (client, incoming) = client_over_tcp(stream)?;
        return Ok(Connection {
            client,
            incoming,
            process: None,
            adapter_id,
            name: format!("port {port}"),
            port: Some(port),
        });
    }
    let Some(spec) = spec else {
        let known: Vec<&str> = ADAPTERS
            .iter()
            .flat_map(|a| a.types.iter().copied())
            .collect();
        return Err(format!(
            "There is no debugger for type \"{kind}\" yet. Supported types: {}.",
            known.join(", ")
        ));
    };
    let program = find_adapter(spec, body)?;
    if spec.tcp {
        let port = free_port().map_err(|e| format!("No free local port: {e}"))?;
        let script = is_js.then(|| find_js_debug(places)).transpose()?;
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|arg| match (*arg, &script) {
                ("{js-debug}", Some(script)) => script.to_string_lossy().into_owned(),
                _ => arg.replace("{port}", &port.to_string()),
            })
            .collect();
        let spawned = jsonrpc::process::spawn(&program, &args, cwd)
            .map_err(|e| format!("Could not start {}: {e}", spec.name))?;
        let mut process = spawned.process;
        drain(spawned.stdout, process.stderr.clone());
        drop(spawned.stdin);
        let stream = connect_tcp(
            &[v4(port)],
            Instant::now() + CONNECT_TIMEOUT,
            Some(&mut process),
        )
        .map_err(|e| with_output(e, &process.stderr))?;
        let (client, incoming) = client_over_tcp(stream)?;
        Ok(Connection {
            client,
            incoming,
            process: Some(process),
            adapter_id,
            name: spec.name.into(),
            port: Some(port),
        })
    } else {
        let args: Vec<String> = spec.args.iter().map(|a| a.to_string()).collect();
        let spawned = jsonrpc::process::spawn(&program, &args, cwd)
            .map_err(|e| format!("Could not start {}: {e}", spec.name))?;
        let (client, incoming) = Client::start(spawned.stdout, spawned.stdin)
            .map_err(|e| format!("Could not talk to {}: {e}", spec.name))?;
        Ok(Connection {
            client,
            incoming,
            process: Some(spawned.process),
            adapter_id,
            name: spec.name.into(),
            port: None,
        })
    }
}

/// Connects a session an adapter asked for (`startDebugging`), of the adapter that
/// serves `kind` and listens on `port`, if it does:
///
/// - debugpy's says itself where it listens (`"connect"`), on this machine only;
/// - an adapter with a port takes another connection there;
/// - any other is started once more.
///
/// Blocks like [`connect`].
pub fn connect_child(
    kind: &str,
    port: Option<u16>,
    body: &mut Map<String, Value>,
    cwd: &Path,
    places: &Places,
) -> Result<Connection, String> {
    // Only launch.json may name another adapter.
    body.remove("debugServer");
    let spec = adapter_for(kind);
    let own = match body.get("connect") {
        Some(connect) if spec.is_some_and(|s| s.name == "debugpy") => Some(local_port(connect)?),
        _ => None,
    };
    let Some(port) = own.or(port) else {
        return connect(kind, body, cwd, places);
    };
    let adapter_id = (body.get("type").and_then(Value::as_str))
        .unwrap_or(spec.map_or(kind, |s| s.adapter_id))
        .to_string();
    let stream = connect_tcp(&[v4(port)], Instant::now() + CONNECT_TIMEOUT, None)?;
    let (client, incoming) = client_over_tcp(stream)?;
    Ok(Connection {
        client,
        incoming,
        process: None,
        adapter_id,
        name: spec.map_or(kind, |s| s.name).into(),
        port: Some(port),
    })
}

/// The port of a `{"host", "port"}`, which must be on this machine.
fn local_port(connect: &Value) -> Result<u16, String> {
    let host = connect.get("host").map_or(Some("127.0.0.1"), Value::as_str);
    if !matches!(host, Some("127.0.0.1" | "localhost")) {
        return Err("The debugger asked to connect to another machine.".into());
    }
    (connect.get("port").and_then(Value::as_u64))
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .ok_or_else(|| "The debugger asked to connect without a port.".into())
}

/// Starts an adapter program an extension names (VS Code's `DebugAdapterExecutable`, or
/// the program its manifest contributes) the way known ones start: an argument list, no
/// shell, inside the editor's process tree. `program` is the absolute path already found.
pub fn start_program(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    name: &str,
    adapter_id: &str,
) -> Result<Connection, String> {
    if !program.is_absolute() {
        return Err(format!("{name}: the adapter's program was not found."));
    }
    let spawned = jsonrpc::process::spawn_with_env(program, args, cwd, env)
        .map_err(|e| format!("Could not start {name}: {e}"))?;
    let (client, incoming) = Client::start(spawned.stdout, spawned.stdin)
        .map_err(|e| format!("Could not talk to {name}: {e}"))?;
    Ok(Connection {
        client,
        incoming,
        process: Some(spawned.process),
        adapter_id: adapter_id.to_owned(),
        name: name.to_owned(),
        port: None,
    })
}

/// The addresses of `host`, which must be this machine: `127.0.0.1`, `::1` or
/// `localhost` (no name is looked up). None for any other.
pub fn local_addresses(host: Option<&str>, port: u16) -> Option<Vec<SocketAddr>> {
    let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    match host.map(|h| h.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "127.0.0.1") => Some(vec![v4(port)]),
        Some("::1" | "[::1]") => Some(vec![v6]),
        Some("localhost") => Some(vec![v4(port), v6]),
        Some(_) => None,
    }
}

/// Connects to an adapter that already listens on this machine (VS Code's
/// `DebugAdapterServer`). Any other machine is refused. Blocks like [`connect`].
pub fn connect_server(
    host: Option<&str>,
    port: u16,
    name: &str,
    adapter_id: &str,
) -> Result<Connection, String> {
    let addrs = local_addresses(host, port)
        .filter(|_| port != 0)
        .ok_or("A debug adapter may only be reached on this computer, on a port.")?;
    let stream = connect_tcp(&addrs, Instant::now() + CONNECT_TIMEOUT, None)?;
    let (client, incoming) = client_over_tcp(stream)?;
    Ok(Connection {
        client,
        incoming,
        process: None,
        adapter_id: adapter_id.to_owned(),
        name: name.to_owned(),
        port: Some(port),
    })
}

/// Whether starting a configuration of type `kind` (with its resolved `body`) needs
/// js-debug on this machine and none of the places has it. A `debugServer`
/// configuration connects to an adapter that is already running, so it needs none.
pub fn misses_js_debug(kind: &str, body: &Map<String, Value>, places: &Places) -> bool {
    adapter_for(kind).is_some_and(|spec| spec.name == "js-debug")
        && !body.contains_key("debugServer")
        && find_js_debug(places).is_err()
}

/// js-debug's script in the first of the places that has it.
fn find_js_debug(places: &Places) -> Result<PathBuf, String> {
    let inside = |place: &PathBuf| {
        if place.is_file() {
            return Some(place.clone());
        }
        JS_DEBUG_FOLDERS
            .iter()
            .map(|folder| place.join(folder).join(JS_DEBUG))
            .find(|p| p.is_file())
    };
    places.js_debug.iter().find_map(inside).ok_or_else(|| {
        let folder = places.js_debug.last().map_or_else(
            || "a folder".to_string(),
            |p| p.to_string_lossy().into_owned(),
        );
        format!(
            "The JavaScript debugger was not found. Run \"Download the JavaScript \
             Debugger\", unpack js-debug-dap (from \
             github.com/microsoft/vscode-js-debug/releases) in {folder}, or set \
             \"debug.javascript.adapter\" to where it is."
        )
    })
}

/// The adapter's program: debugpy runs in the configuration's `"python"` when it
/// names one; otherwise the first of the spec's programs on PATH.
fn find_adapter(spec: &AdapterSpec, body: &Map<String, Value>) -> Result<PathBuf, String> {
    if spec.adapter_id == "debugpy"
        && let Some(python) = body.get("python")
    {
        let python = python
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or("\"python\" must be the path of a Python program")?;
        return procs::find_program(python).ok_or_else(|| {
            format!("\"{python}\" was not found (\"python\" in the configuration).")
        });
    }
    spec.programs
        .iter()
        .find_map(|p| procs::find_program(p))
        .ok_or_else(|| format!("{} was not found on PATH. {}", spec.name, spec.hint))
}

fn free_port() -> std::io::Result<u16> {
    // The OS picks a free port; it is released for the adapter to take. Another local
    // program could take it first, in which case connecting fails or reaches that
    // program, which then gets nothing it could not already see as the same user.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

fn v4(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Connects to the first of `addrs` (all on this machine) that answers, retrying until
/// `deadline` (the adapter may still be starting), and giving up early if the adapter
/// exits.
fn connect_tcp(
    addrs: &[SocketAddr],
    deadline: Instant,
    mut process: Option<&mut ServerProcess>,
) -> Result<TcpStream, String> {
    let port = addrs.first().map_or(0, SocketAddr::port);
    loop {
        let mut last = None;
        for addr in addrs {
            match TcpStream::connect_timeout(addr, Duration::from_millis(500)) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Err(err) => last = Some(err),
            }
        }
        let Some(err) = last else {
            return Err("No address to connect to.".into());
        };
        if let Some(process) = process.as_deref_mut()
            && let Some(status) = process.exited()
        {
            return Err(format!("The debug adapter exited ({status})"));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Could not connect to the debug adapter on port {port}: {err}"
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn client_over_tcp(stream: TcpStream) -> Result<(Client, mpsc::Receiver<Incoming>), String> {
    let reader = stream
        .try_clone()
        .map_err(|e| format!("Could not talk to the debug adapter: {e}"))?;
    Client::start(reader, stream).map_err(|e| format!("Could not talk to the debug adapter: {e}"))
}

/// Keeps an adapter's standard output (unused when it talks over a port) flowing into
/// its bounded log, so it never blocks on a full pipe.
fn drain(stdout: impl Read + Send + 'static, log: StderrLog) {
    let _ = std::thread::Builder::new()
        .name("dap-stdout".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.by_ref().take(8 * 1024).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => log.push(String::from_utf8_lossy(&line).trim_end().to_string()),
                }
            }
        });
}

/// An error with the adapter's last line of output, which usually says why.
pub fn with_output(error: String, log: &StderrLog) -> String {
    match log.last_line() {
        Some(line) => format!("{error}: {}", line.trim()),
        None => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_type_has_one_adapter() {
        let mut seen = std::collections::HashSet::new();
        for spec in ADAPTERS {
            assert!(!spec.programs.is_empty());
            assert_eq!(spec.tcp, spec.args.iter().any(|a| a.contains("{port}")));
            for t in spec.types {
                assert!(seen.insert(*t), "{t} twice");
                assert_eq!(adapter_for(t).unwrap().name, spec.name);
            }
        }
        assert!(adapter_for("cppvsdbg").is_none());
    }

    #[test]
    fn unknown_types_and_bad_settings_are_explained() {
        let cwd = std::env::temp_dir();
        let connect = |kind: &str, body: &mut Map<String, Value>, cwd: &Path| {
            super::connect(kind, body, cwd, &Places::default())
        };
        let err = connect("cppvsdbg", &mut Map::new(), &cwd).err().unwrap();
        assert!(
            err.contains("no debugger") && err.contains("debugpy"),
            "{err}"
        );
        let mut body = Map::new();
        body.insert("debugServer".into(), Value::from("x"));
        assert!(
            connect("debugpy", &mut body, &cwd)
                .err()
                .unwrap()
                .contains("port")
        );
        let mut body = Map::new();
        body.insert("python".into(), Value::from("no-such-python-here"));
        assert!(
            connect("debugpy", &mut body, &cwd)
                .err()
                .unwrap()
                .contains("was not found")
        );
    }

    #[test]
    fn dart_configurations_of_flutter_projects_use_flutter() {
        let base = std::env::temp_dir().join(format!("dap-dart-{}", std::process::id()));
        let app = base.join("ws").join("app");
        std::fs::create_dir_all(app.join("lib")).unwrap();
        // Outside the open folder: never looked at.
        std::fs::write(base.join("pubspec.yaml"), "    sdk: flutter\n").unwrap();
        let ws = base.join("ws");
        let body = |program: &str| {
            let mut body = Map::new();
            body.insert("program".into(), Value::from(program));
            body
        };
        assert_eq!(dart_or_flutter(&body("app/lib/main.dart"), &ws), "dart");
        std::fs::write(
            app.join("pubspec.yaml"),
            "dependencies:\n  flutter:\n    sdk: flutter\n",
        )
        .unwrap();
        assert_eq!(dart_or_flutter(&body("app/lib/main.dart"), &ws), "flutter");
        let absolute = app.join("lib").join("main.dart");
        let absolute = absolute.to_string_lossy();
        assert_eq!(dart_or_flutter(&body(&absolute), &ws), "flutter");
        assert_eq!(dart_or_flutter(&body("bin/tool.dart"), &ws), "dart");
        let mut only_cwd = Map::new();
        only_cwd.insert("cwd".into(), Value::from("app"));
        assert_eq!(dart_or_flutter(&only_cwd, &ws), "flutter");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn debug_server_connects_to_a_local_port() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = std::thread::spawn(move || listener.accept().map(|_| ()));
        let mut body = Map::new();
        body.insert("debugServer".into(), Value::from(port));
        let places = Places::default();
        let cwd = std::env::temp_dir();
        let connection = connect("anything", &mut body, &cwd, &places).unwrap();
        assert!(connection.process.is_none());
        assert_eq!(connection.adapter_id, "anything");
        assert_eq!(connection.port, Some(port));
        accept.join().unwrap().unwrap();
    }

    #[test]
    fn child_sessions_connect_to_the_adapter_that_asked() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = std::thread::spawn(move || {
            for _ in 0..2 {
                listener.accept().unwrap();
            }
        });
        let cwd = std::env::temp_dir();
        let child = |kind: &str, port, body: Value| {
            let Value::Object(mut body) = body else {
                panic!("not an object")
            };
            connect_child(kind, port, &mut body, &cwd, &Places::default())
        };
        // The same server, whatever the configuration says of another.
        let js = json!({"type": "pwa-node", "debugServer": 1, "connect": {"port": 1}});
        let js = child("node", Some(port), js).unwrap();
        assert_eq!(js.adapter_id, "pwa-node");
        assert!(js.process.is_none());
        // debugpy says where.
        let own = json!({"connect": {"host": "127.0.0.1", "port": port}});
        let python = child("debugpy", None, own).unwrap();
        assert_eq!(python.port, Some(port));
        accept.join().unwrap();
        let error = |body| child("debugpy", None, body).err().unwrap();
        let away = json!({"connect": {"host": "example.com", "port": 5}});
        assert!(error(away).contains("another machine"));
        assert!(error(json!({"connect": {"port": 0}})).contains("without a port"));
    }

    #[test]
    fn servers_of_extensions_are_on_this_computer_only() {
        assert_eq!(local_addresses(None, 5).unwrap(), [v4(5)]);
        assert_eq!(local_addresses(Some("LocalHost"), 5).unwrap().len(), 2);
        assert!(local_addresses(Some("::1"), 5).unwrap()[0].is_ipv6());
        for away in ["example.com", "10.0.0.1", "0.0.0.0", "127.0.0.2", "::"] {
            assert!(local_addresses(Some(away), 5).is_none(), "{away}");
            assert!(connect_server(Some(away), 5, "x", "x").is_err());
        }
        assert!(connect_server(None, 0, "x", "x").is_err());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = std::thread::spawn(move || listener.accept().map(|_| ()));
        let connection = connect_server(Some("localhost"), port, "mock", "mock").unwrap();
        assert_eq!(
            (connection.port, connection.process.is_none()),
            (Some(port), true)
        );
        accept.join().unwrap().unwrap();
    }

    #[test]
    fn programs_of_extensions_start_from_where_they_were_found() {
        let cwd = std::env::temp_dir();
        let error = start_program(Path::new("relative"), &[], &cwd, &[], "mock", "mock");
        assert!(error.err().unwrap().contains("not found"));
    }

    #[test]
    fn js_debug_is_found_where_it_was_unpacked() {
        let base = std::env::temp_dir().join(format!("dap-js-{}", std::process::id()));
        let src = base.join("js-debug").join("src");
        std::fs::create_dir_all(&src).unwrap();
        let places = |list: &[&Path]| Places {
            js_debug: list.iter().map(|p| p.to_path_buf()).collect(),
        };
        let missing = find_js_debug(&places(&[&base])).unwrap_err();
        assert!(missing.contains("js-debug-dap") && missing.contains("debug.javascript.adapter"));
        let script = src.join(JS_DEBUG);
        std::fs::write(&script, "").unwrap();
        for place in [&base, &base.join("js-debug"), &src, &script] {
            let found = find_js_debug(&places(&[Path::new("nowhere"), place])).unwrap();
            assert!(found.is_file() && found.ends_with(JS_DEBUG), "{found:?}");
        }
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn only_a_js_debug_that_would_be_started_here_can_be_missing() {
        let nowhere = Places {
            js_debug: vec![std::env::temp_dir().join("dap-js-nowhere-at-all")],
        };
        let body = |v: Value| v.as_object().cloned().unwrap_or_default();
        let plain = body(json!({"program": "app.js"}));
        for kind in ["node", "pwa-node", "chrome", "msedge"] {
            assert!(misses_js_debug(kind, &plain, &nowhere), "{kind}");
        }
        assert!(!misses_js_debug(
            "node",
            &body(json!({"debugServer": 4711})),
            &nowhere
        ));
        assert!(!misses_js_debug("debugpy", &plain, &nowhere));
        assert!(!misses_js_debug("no such type", &plain, &nowhere));
    }
}
